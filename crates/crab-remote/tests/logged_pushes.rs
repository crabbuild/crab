//! Push real Git history the way a log owner does: prepare, accept, then install.
#![cfg(feature = "publication")]

use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    panic::AssertUnwindSafe,
    path::Path,
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use crab_git::{
    incoming_pack::{ReceiveLimits, ScratchSpace},
    receive_plan::{GraphLimits, RefPolicy, RefUpdate},
    repack::NativeFetch,
};
use crab_metadata::{
    capsule_protocol::{
        BrowseIndexes, CapturedVisibility, Closure, MAX_CAPSULES_PER_RUN, VisibilityReconciliation,
        load_retained_browse_indexes,
    },
    path_state::{PathStateIndex, load_path_state},
    split_commit_graph::{SplitCommitGraph, load_split_commit_graph},
};
use crab_read::{
    FetchNegotiation, FetchSelection, PackPlan, ReadError, UploadPackFilter, UploadPackRequest,
    capsule_protocol::{CapsuleReadLimits, CapsuleRepositoryCapture, CapsuleRepositoryView},
    parse_upload_pack_filter, plan_upload_pack,
};
use crab_remote::{
    browse_indexes,
    checkpoint::{Publisher, maintain_capsule_repository_observed},
    prepare::BranchHistory,
};
use crab_remote_git::{
    GeneratedPack, ObjectLimits, OperationKind, OperationLimits, RemoteGitRepository,
    RemoteGitRuntime, RepositoryIdentity, RepositoryOptions,
};
use crab_storage::{
    PendingObjects, StorageObservation, StorageObserver, StorageOperation, Store, StoreLayout,
    VerifiedReadCache,
    test_support::{CountingObjectStore, ObjectReadKind},
};
use crab_write::capsule_protocol::{
    InstalledHeads, LogEntry, LoggedPublication, OriginWrites, install_logged,
};
use futures_util::FutureExt;
use gix_hash::ObjectId;
use object_store::{
    ObjectStore,
    throttle::{ThrottleConfig, ThrottledStore},
};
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
    max_ref_updates: 1024,
    max_graph_steps: 100_000_000,
    max_object_bytes: 64 * 1024 * 1024,
    max_read_bytes: LIMIT,
};

const MAIN: &str = "refs/heads/main";
const PERSON: &str = "Test <test@example.invalid> 1700000000 +0000";

/// Somebody who writes a commit some seconds later.
fn person(seconds: usize) -> String {
    format!(
        "Test <test@example.invalid> {} +0000",
        1_700_000_000 + seconds
    )
}

fn setting(name: &str, default: usize) -> usize {
    std::env::var(name).map_or(default, |value| value.parse().unwrap())
}

fn git(directory: &Path, args: &[&str], input: &[u8]) -> Vec<u8> {
    let output = try_git(directory, args, input);
    output.unwrap_or_else(|| panic!("git {args:?}"))
}

/// Run Git, and return its output if it succeeds.
fn try_git(directory: &Path, args: &[&str], input: &[u8]) -> Option<Vec<u8>> {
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
    output.status.success().then_some(output.stdout)
}

/// Import marked commits, and list them by mark. Its branches replace earlier ones.
fn import(directory: &Path, stream: &[u8]) -> Vec<ObjectId> {
    git(directory, &["init", "--bare", "--quiet", "."], b"");
    let args = ["fast-import", "--force", "--quiet", "--export-marks=marks"];
    git(directory, &args, stream);
    let marks = std::fs::read_to_string(directory.join("marks")).unwrap();
    let mut commits = marks
        .lines()
        .map(|line| {
            let (mark, oid) = line.split_once(' ').unwrap();
            let mark = mark[1..].parse::<usize>().unwrap();
            (mark, ObjectId::from_hex(oid.as_bytes()).unwrap())
        })
        .collect::<Vec<_>>();
    commits.sort_unstable_by_key(|(mark, _)| *mark);
    commits.into_iter().map(|(_, commit)| commit).collect()
}

/// One base commit with `files` files, then `pushes` commits spread over `branches`.
fn history(
    directory: &Path,
    files: usize,
    branches: usize,
    pushes: usize,
) -> (ObjectId, Vec<ObjectId>) {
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
        writeln!(stream, "committer {}\ndata 4\npush", person(push + 1)).unwrap();
        if push < branches {
            writeln!(stream, "from :1").unwrap();
        }
        let content = blake3::hash(&(files + push).to_le_bytes())
            .to_hex()
            .repeat(16);
        // A directory that grew with every push would make each one cost more.
        let file = push / branches % 100;
        writeln!(stream, "M 100644 inline perf/{branch}/{file:06}").unwrap();
        writeln!(stream, "data {}\n{content}", content.len()).unwrap();
    }
    let mut commits = import(directory, &stream).into_iter();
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
    /// The origin alone. Only the capture and its views read accepted leaves.
    layout: StoreLayout<Store>,
    runtime: Arc<RemoteGitRuntime>,
    capture: CapsuleRepositoryCapture,
    /// The last opened view. Each push continues it, as the server does.
    view: Option<CapsuleRepositoryView>,
    /// What the origin showed at last. The server also keeps it between two sessions.
    origin: Option<(CapsuleRepositoryCapture, CapsuleRepositoryView)>,
    /// Accepted pushes that the origin lacks.
    waiting: Vec<LoggedPublication>,
    installed: InstalledHeads,
    /// What the commits of a long branch added. A new owner does not know it.
    history: Option<Arc<BranchHistory>>,
    /// Whether a checkpoint recorded some of these commits.
    is_recorded: bool,
    /// Whether evidence may build on another ref's current tip.
    borrows: bool,
    /// Refs whose evidence did.
    borrowed: usize,
    /// Whether clients know the refs, and leave out what these reach.
    is_known: bool,
    plans: u64,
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
            origin: None,
            waiting: Vec::new(),
            installed: InstalledHeads::default(),
            history: None,
            is_recorded: false,
            borrows: true,
            borrowed: 0,
            is_known: true,
            plans: 0,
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

    async fn repository(&self, view: &CapsuleRepositoryView) -> RemoteGitRepository {
        repository(&self.layout, &self.runtime, view).await
    }

    /// Bring every accepted push to the origin.
    async fn install(&mut self) {
        self.install_first(self.waiting.len()).await;
    }

    async fn install_first(&mut self, count: usize) {
        let entries = self.waiting[..count].iter().map(|logged| LogEntry {
            accepted: &logged.accepted,
            leaf: Some(&logged.leaf),
        });
        let entries = entries.collect::<Vec<_>>();
        let root = self.capture.root_snapshot().record().root();
        let limit = OriginWrites::default();
        install_logged(&self.layout, root, &entries, &mut self.installed, &limit)
            .await
            .unwrap();
        self.waiting.drain(..count);
    }

    async fn show(&mut self, logged: &LoggedPublication) {
        let layout = self.capture.layout();
        let path = layout.capsule_path(logged.accepted.leaf.hash());
        let pending = layout.store().pending_objects().unwrap();
        let body = logged.leaf.bytes().clone();
        pending.insert(&path, body).await.unwrap();
        let next = self.capture.with_accepted([&logged.accepted]);
        self.capture = next.await.unwrap();
    }

    /// Capture the origin and show the pushes that it lacks.
    async fn rebase(&mut self) {
        let (last, view) = self.origin.take().unzip();
        let refs = CapsuleRepositoryCapture::current(self.layout.clone(), last.as_ref(), None);
        let refs = refs.await.unwrap();
        let is_unchanged = last.is_some_and(|last| last.shows_the_same(&refs));
        let view = match view {
            Some(view) if is_unchanged => view,
            Some(view) => refs.git_view_after(&view, LIMITS).await.unwrap(),
            None => refs.git_view(LIMITS).await.unwrap(),
        };
        self.capture = with_leaves(&refs);
        self.view = Some(view.clone());
        self.origin = Some((refs, view));
        for logged in std::mem::take(&mut self.waiting) {
            self.show(&logged).await;
            self.waiting.push(logged);
        }
    }

    /// Fold every push into a checkpoint and capture the new root.
    async fn checkpoint(&mut self) {
        self.install().await;
        self.checkpoint_origin().await;
    }

    /// Fold what the origin has into a checkpoint, while later pushes still wait.
    async fn checkpoint_origin(&mut self) {
        let history = self.history.as_deref().filter(|_| !self.is_recorded);
        maintain(&self.layout, history).await;
        self.is_recorded = true;
        self.rebase().await;
    }

    async fn push(&mut self, directory: &Path, updates: Vec<RefUpdate>) {
        let cancel = CancellationToken::new();
        let mut revisions = String::new();
        for new in updates.iter().filter_map(|update| update.new) {
            revisions.push_str(&format!("{new}\n"));
        }
        let scratch = tempfile::tempdir().unwrap();
        let incoming = (!revisions.is_empty()).then(|| {
            let known = self.capture.ref_view().unwrap();
            for tip in known.refs().values().filter(|_| self.is_known) {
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
        let started = Instant::now();
        let repository = self.repository(&view).await;
        self.times.add("2 repository", started);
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
                watched_directory: None,
                retained_tips: Default::default(),
                subtree: None,
                borrow_closures: self.borrows,
                history: self.history.clone(),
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
        let mut prepared = self.times.of("4 prepare", prepared).await.unwrap();
        let history = prepared.take_history();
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
        // The server also draws a new plan for each push.
        self.plans += 1;
        let plan = blake3::hash(&self.plans.to_le_bytes()).to_hex();
        let commit = artifacts.commit_logged(&plan, &heads, &cancel, |_, logged| {
            accepted = Some(logged);
            std::future::ready(Ok(()))
        });
        let committed = self.times.of("6 commit", commit).await.unwrap();
        assert!(matches!(
            committed,
            crab_remote::prepare::CapsuleCommitOutcome::Committed { .. }
        ));
        if history.is_some() {
            self.history = history;
            self.is_recorded = false;
        }
        let accepted = accepted.unwrap();
        let refs = accepted.accepted.refs.iter();
        self.borrowed += refs.filter(|moved| moved.lender.is_some()).count();
        let started = Instant::now();
        self.show(&accepted).await;
        self.times.add("7 accept", started);
        let started = Instant::now();
        self.view = Some(view);
        self.times.add("8 keep view", started);
        self.waiting.push(accepted);
    }
}

fn identity() -> RepositoryIdentity {
    RepositoryIdentity::new("memory", "push-cost", 1).unwrap()
}

fn options() -> RepositoryOptions {
    let limits = OperationLimits {
        max_logical_objects: 100_000_000,
        max_storage_requests: 1_000_000,
        ..OperationLimits::default()
    };
    RepositoryOptions::new(ObjectLimits::default(), limits).unwrap()
}

async fn repository(
    layout: &StoreLayout<Store>,
    runtime: &Arc<RemoteGitRuntime>,
    view: &CapsuleRepositoryView,
) -> RemoteGitRepository {
    view.git_repository_from_store(
        layout.clone(),
        identity(),
        Arc::clone(runtime),
        options(),
        LIMIT,
        &CancellationToken::new(),
        None,
    )
    .await
    .unwrap()
}

async fn capture(layout: &StoreLayout<Store>) -> CapsuleRepositoryCapture {
    let refs = CapsuleRepositoryCapture::current(layout.clone(), None, None);
    with_leaves(&refs.await.unwrap())
}

/// Refs of the origin for views that also read leaves of their own.
fn with_leaves(refs: &CapsuleRepositoryCapture) -> CapsuleRepositoryCapture {
    // A test that observes these reads brings a store with such leaves.
    let layout = refs.layout();
    refs.with_layout(layout.with_pending_objects(&PendingObjects::default()))
}

/// Fold what the origin has into a checkpoint, as the server does.
async fn maintain(layout: &StoreLayout<Store>, history: Option<&BranchHistory>) {
    let cancel = CancellationToken::new();
    let publisher = Publisher {
        history,
        answers_reads: true,
        ..Publisher::default()
    };
    maintain_capsule_repository_observed(layout, 1, u64::MAX, LIMIT, &cancel, publisher)
        .await
        .unwrap();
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
    tags: Vec<ObjectId>,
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
            tags: Vec::new(),
            parents: BTreeMap::new(),
        }
    }

    /// Commit a few changes, or a whole older state again. Contents repeat, so
    /// single files move and return too.
    fn commit(&mut self, parents: Vec<ObjectId>) -> ObjectId {
        let number = self.commits.len();
        let message = format!("commit {number}");
        // Some clocks are wrong.
        let written = match self.random.below(4) {
            0 => person(self.random.below(1000)),
            _ => person(number),
        };
        let mut stream = format!("commit refs/scratch/{number}\nmark :1\ncommitter {written}\n");
        stream.push_str(&format!("data {}\n{message}\n", message.len()));
        for (position, parent) in parents.iter().enumerate() {
            let relation = if position == 0 { "from" } else { "merge" };
            stream.push_str(&format!("{relation} {parent}\n"));
        }
        let mut changes = 1 + self.random.below(3);
        if !self.commits.is_empty() && self.random.below(5) == 0 {
            let older = format!("{}^{{tree}}", self.random.pick(&self.commits));
            let tree = git(self.directory.path(), &["rev-parse", &older], b"");
            let tree = String::from_utf8(tree).unwrap();
            stream.push_str(&format!("M 040000 {} \"\"\n", tree.trim_end()));
            changes = 0;
        }
        for _ in 0..changes {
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

    /// Commit many versions of one large file. Git sends most of them as deltas, and the
    /// repository stores such a pack as it came.
    fn grow(&mut self, old: ObjectId) -> ObjectId {
        const LINES: usize = 512;
        let line = |number: usize| blake3::hash(&number.to_le_bytes()).to_hex().repeat(2);
        let mut lines = (0..LINES).map(line).collect::<Vec<_>>();
        let first = self.commits.len();
        let mut stream = String::new();
        for version in 0..24 {
            let mark = version + 1;
            let written = person(first + version);
            stream.push_str(&format!("commit refs/scratch/{first}\nmark :{mark}\n"));
            stream.push_str(&format!("committer {written}\ndata 4\ngrow\n"));
            if version == 0 {
                stream.push_str(&format!("from {old}\n"));
            }
            lines[self.random.below(LINES)] = line(self.random.below(1 << 20));
            let content = lines.concat();
            stream.push_str(&format!(
                "M 100644 inline d0/large\ndata {}\n{content}\n",
                content.len()
            ));
        }
        let mut tip = old;
        for commit in import(self.directory.path(), stream.as_bytes()) {
            self.commits.push(commit);
            self.parents.insert(commit, vec![tip]);
            tip = commit;
        }
        tip
    }

    /// Tag a commit, or an older tag.
    fn tag(&mut self, name: &str) -> ObjectId {
        let (kind, target) = match self.random.below(3) {
            0 if !self.tags.is_empty() => ("tag", self.random.pick(&self.tags)),
            _ => ("commit", self.random.pick(&self.commits)),
        };
        let number = self.random.below(1000);
        let tag =
            format!("object {target}\ntype {kind}\ntag {name}\ntagger {PERSON}\n\n{number}\n");
        let tag = git(self.directory.path(), &["mktag"], tag.as_bytes());
        let tag = ObjectId::from_hex(tag.trim_ascii_end()).unwrap();
        self.tags.push(tag);
        tag
    }

    /// Merge more commits than a plan compares, some of them more than once.
    fn merge_many(&mut self, old: ObjectId) -> ObjectId {
        let mut parents = vec![old];
        parents.extend((0..24).map(|_| self.random.pick(&self.commits)));
        self.commit(parents)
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
        Some(match self.random.below(13) {
            0 if name != MAIN => return None,
            1 => any,
            2 => self.commit(vec![old, any]),
            3 => self.commit(Vec::new()),
            // Rewrite the last commit, or the last two of them as one.
            4 | 5 => self.commit(self.parents[&old].clone()),
            6 => self.merge_many(old),
            7 | 8 => self.grow(old),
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
        let tip = ObjectId::from_hex(tip.as_bytes()).unwrap();
        let objects = self.closure([&tip]).into_iter();
        objects.map(|oid| oid.to_string()).collect()
    }

    /// Every object that Git reaches from any of `tips`.
    fn closure<'a>(&self, tips: impl IntoIterator<Item = &'a ObjectId>) -> BTreeSet<ObjectId> {
        missing(self.directory.path(), tips, &[], None)
    }
}

/// The objects that Git sends for `tips` to a client that has `held`.
fn missing<'a>(
    directory: &Path,
    tips: impl IntoIterator<Item = &'a ObjectId>,
    held: &[ObjectId],
    filter: Option<&str>,
) -> BTreeSet<ObjectId> {
    let filter = filter.map(|filter| format!("--filter={filter}"));
    let mut args = vec!["rev-list", "--objects", "--no-object-names", "--stdin"];
    args.extend(filter.as_deref());
    let tips = tips.into_iter().map(|tip| format!("{tip}\n"));
    let held = held.iter().map(|have| format!("^{have}\n"));
    let revisions = tips.chain(held).collect::<String>();
    object_ids(&git(directory, &args, revisions.as_bytes()))
}

fn parsed(filter: Option<&str>) -> UploadPackFilter {
    let filter = filter.map(|filter| parse_upload_pack_filter(filter).unwrap());
    filter.unwrap_or_default()
}

/// Parse one object ID per line.
fn object_ids(lines: &[u8]) -> BTreeSet<ObjectId> {
    let lines = lines.split(|byte| *byte == b'\n');
    let lines = lines.filter(|oid| !oid.is_empty());
    lines.map(|oid| ObjectId::from_hex(oid).unwrap()).collect()
}

/// A continued view must equal a fresh one, and its closures what Git reaches.
async fn assert_view(session: &Session, developer: &Developer, step: &str) {
    let view = session.open().await;
    let fresh = session.capture.git_view(LIMITS).await.unwrap();
    assert_eq!(view.refs(), fresh.refs(), "{step}");
    assert_eq!(view.peeled_refs(), fresh.peeled_refs(), "{step}");
    // Heads outlive deleted branches, and a checkpoint can name refs without a head.
    let heads = session.capture.committed_ref_heads();
    let headed = heads.map(|head| head.unwrap().ref_name().to_owned());
    for name in fresh.refs().keys().cloned().chain(headed) {
        let tip = fresh.refs().get(&name).map(String::as_str);
        assert_eq!(session.capture.tip(&name), tip, "{step}: {name}");
    }
    assert_eq!(
        view.visible_ref_transactions(),
        fresh.visible_ref_transactions(),
        "{step}"
    );
    assert_eq!(view.git_snapshot().unwrap(), fresh.git_snapshot().unwrap());
    // A continued view lists runs as they arrived, a fresh one by ref name.
    let runs = |view: &CapsuleRepositoryView| {
        let pointers = view.capsule_run_pointers().iter().cloned();
        let sources = view.capsule_run_sources().iter().cloned();
        let mut runs = (pointers.collect::<Vec<_>>(), sources.collect::<Vec<_>>());
        runs.0.sort_by(|left, right| left.hash().cmp(right.hash()));
        runs.1
            .sort_by(|left, right| left.object_hash().cmp(right.object_hash()));
        runs
    };
    assert_eq!(runs(&view), runs(&fresh), "{step}");
    let transactions = |view: &CapsuleRepositoryView| {
        let controls = view.capsule_controls().iter();
        controls
            .map(|control| control.transaction_id().to_owned())
            .collect::<BTreeSet<_>>()
    };
    assert_eq!(transactions(&view), transactions(&fresh), "{step}");
    let names = fresh.refs().keys().cloned().collect::<Vec<_>>();
    // Fetch planning walks these steps by object ID, whatever their order.
    let mut steps = view.tip_bound_transitions(&names).await.unwrap();
    let mut expected = fresh.tip_bound_transitions(&names).await.unwrap();
    for steps in steps.values_mut().chain(expected.values_mut()) {
        steps.sort_by_cached_key(|step| format!("{step:?}"));
    }
    assert_eq!(steps, expected, "{step}");
    for name in &names {
        assert_eq!(view.ref_capsule_count(name), fresh.ref_capsule_count(name));
        assert_eq!(
            view.ref_frontier_bytes(name),
            fresh.ref_frontier_bytes(name)
        );
    }
    assert_closures(&view, developer, step).await;
}

/// Both forms of a view's closures must hold exactly what Git reaches.
async fn assert_closures(view: &CapsuleRepositoryView, developer: &Developer, step: &str) {
    // The complete index applies every control in the view's own order.
    let index = view.git_visibility_index().await.unwrap().ref_closures();
    let VisibilityReconciliation::Paged(closures) = view.git_visibility().await.unwrap() else {
        panic!("a Git view reads its closures by page");
    };
    let (mut all, mut together) = (Vec::new(), BTreeSet::new());
    for (name, tip) in view.refs() {
        let expected = developer.reachable(tip);
        assert_eq!(index[name], expected, "{step}: {name}");
        let closure = closures.closure(name).unwrap();
        assert!(
            listed(&closures, &[closure]).await == expected,
            "{step}: {name}"
        );
        all.push(closure);
        together.extend(expected);
    }
    assert_eq!(index.len(), view.refs().len(), "{step}");
    assert!(together.into_iter().eq(listed(&closures, &all).await));
}

/// List what some closures hold together.
async fn listed(closures: &CapturedVisibility, of: &[Closure]) -> Vec<String> {
    let objects = closures.objects_in(of).await.unwrap();
    let objects = objects.iter().map(|oid| ObjectId::from(*oid).to_string());
    objects.collect()
}

/// How many objects planned fetches send, and how many Git itself would send.
#[derive(Clone, Copy, Default)]
struct Fetched {
    planned: usize,
    stock: usize,
    /// Objects of the clients that the sent deltas build on.
    bases: usize,
}

/// A client's clone or fetch must bring all that it lacks and nothing that it cannot see.
async fn assert_fetch(session: &Session, developer: &mut Developer, step: &str) -> Fetched {
    let cancel = CancellationToken::new();
    let view = session.open().await;
    let repository = session.repository(&view).await;
    let VisibilityReconciliation::Paged(closures) = view.git_visibility().await.unwrap() else {
        panic!("a Git view reads its closures by page");
    };
    let mut refs = repository.refs().clone();
    if developer.random.below(4) == 0 {
        refs.entries.retain(|_| developer.random.below(3) > 0);
    }
    let mut targets = Vec::new();
    for reference in &refs.entries {
        targets.extend([Some(reference.target), reference.peeled]);
    }
    let targets = targets.into_iter().flatten().collect::<Vec<_>>();
    if targets.is_empty() {
        return Fetched::default();
    }
    let visible = developer.closure(&targets);
    let mut commits = developer.commits.iter();
    if let Some(hidden) = commits.find(|commit| !visible.contains(*commit)) {
        let refused = FetchNegotiation::open(&closures, &refs, &[*hidden], &[], &cancel).await;
        let is_refused = matches!(refused, Err(ReadError::UnauthorizedObject));
        assert!(is_refused, "{step}: {hidden}");
    }
    let reachable = visible.iter().copied().collect::<Vec<_>>();
    let mut wants = Vec::new();
    for _ in 0..=developer.random.below(3) {
        let targets = match developer.random.below(6) {
            0 => &reachable,
            _ => &targets,
        };
        wants.push(developer.random.pick(targets));
    }
    let mut haves = Vec::new();
    for _ in 0..developer.random.below(6) {
        let have = match developer.random.below(8) {
            0 => developer.random.pick(&reachable),
            1..=3 => developer.random.pick(&targets),
            _ => developer.random.pick(&developer.commits),
        };
        if !haves.contains(&have) {
            haves.push(have);
        }
    }
    let mut filter = match developer.random.below(6) {
        0 => Some("blob:none"),
        1 => Some("tree:0"),
        2 => Some("object:type=commit"),
        _ => None,
    };
    // A client asks for content that it left out without telling what it has.
    if developer.random.below(8) == 0 {
        wants.extend((0..8).map(|_| developer.random.pick(&reachable)));
        haves.clear();
        filter = Some("blob:none");
    }
    let common = haves.iter().filter(|have| visible.contains(*have));
    let common = common.copied().collect::<Vec<_>>();

    let step = format!("{step}: fetch {wants:?} with {haves:?} and filter {filter:?}");
    let mut negotiation = FetchNegotiation::open(&closures, &refs, &wants, &haves, &cancel)
        .await
        .unwrap();
    // A request without `done` asks this first.
    if developer.random.below(2) == 0 {
        let reaches = |want| {
            let closure = developer.closure([want]);
            common.iter().any(|have| closure.contains(have))
        };
        let is_ready = negotiation.is_ready().await.unwrap();
        assert!(is_ready || !wants.iter().all(reaches), "{step}");
        assert!(!is_ready || !common.is_empty(), "{step}");
    }
    if developer.random.below(4) == 0 {
        assert_eq!(negotiation.common_haves().await.unwrap(), common, "{step}");
    }
    let request = UploadPackRequest {
        wants: wants.clone(),
        haves,
        include_tags: developer.random.below(2) == 0,
        filter: parsed(filter),
        ..UploadPackRequest::default()
    };
    // No history here is long, and all packs tell the types of their objects.
    let selection = negotiation.plan(&repository, &request).await.unwrap();
    let Some(FetchSelection::Planned(plan)) = selection else {
        panic!("{step}: {selection:?}");
    };
    let sent = plan.object_ids.iter().copied().collect::<BTreeSet<_>>();
    assert_eq!(sent.len(), plan.object_ids.len(), "{step}");
    let directory = developer.directory.path();
    let held = missing(directory, &common, &[], filter);
    for tag in &refs.entries {
        if request.include_tags && tag.peeled.is_some_and(|peeled| sent.contains(&peeled)) {
            assert!(sent.contains(&tag.target), "{step}: {}", tag.name);
            wants.push(tag.target);
        }
    }
    // Git drops an object that a request names if its filter first meets that object
    // below another one. A plan holds whatever the client asks for.
    let mut wanted = missing(directory, &wants, &[], filter);
    wanted.extend(&wants);
    let lacked = &(&wanted - &held) - &sent;
    assert!(lacked.is_empty(), "{step}: it lacks {lacked:?}");
    let hidden = &sent - &wanted;
    assert!(hidden.is_empty(), "{step}: it also gets {hidden:?}");
    let pack = generate(&repository, &plan).await;
    Fetched {
        planned: sent.len(),
        stock: missing(directory, &wants, &common, filter).len(),
        bases: receive(directory, filter, &common, &pack, &wanted, &step),
    }
}

/// Plan a request that needs no native Git.
async fn planned(
    repository: &RemoteGitRepository,
    view: &CapsuleRepositoryView,
    request: &UploadPackRequest,
) -> PackPlan {
    let VisibilityReconciliation::Paged(closures) = view.git_visibility().await.unwrap() else {
        panic!("a Git view reads its closures by page");
    };
    let cancel = CancellationToken::new();
    let (wants, haves) = (&request.wants, &request.haves);
    let refs = repository.refs();
    let negotiation = FetchNegotiation::open(&closures, refs, wants, haves, &cancel);
    let selection = negotiation.await.unwrap().plan(repository, request).await;
    let Some(FetchSelection::Planned(plan)) = selection.unwrap() else {
        panic!("a short history needs no native Git");
    };
    *plan
}

/// Generate the planned pack for a client that accepts thin ones.
async fn generate(repository: &RemoteGitRepository, plan: &PackPlan) -> GeneratedPack {
    let (haves, completed) = (&plan.common_haves, plan.completed.as_ref());
    let (objects, versions) = (&plan.object_ids, &plan.versions);
    let cancel = CancellationToken::new();
    let pack =
        repository.generate_pack_with_bases(objects, haves, completed, versions, None, &cancel);
    pack.await.unwrap()
}

/// Add a pack to a client that has only what Git sends for `haves`. It must then have
/// all of `wanted`. Returns how many of its own objects the pack's deltas need.
fn receive(
    directory: &Path,
    filter: Option<&str>,
    haves: &[ObjectId],
    pack: &GeneratedPack,
    wanted: &BTreeSet<ObjectId>,
    step: &str,
) -> usize {
    let filter = filter.map(|filter| format!("--filter={filter}"));
    let mut args = vec!["pack-objects", "--stdout", "--revs", "--quiet"];
    args.extend(filter.as_deref());
    let haves = haves.iter().map(|have| format!("{have}\n"));
    let held = git(directory, &args, haves.collect::<String>().as_bytes());
    let client = tempfile::tempdir().unwrap();
    git(client.path(), &["init", "--bare", "--quiet", "."], b"");
    git(client.path(), &["index-pack", "--stdin"], &held);
    let sent = std::fs::read(pack.path()).unwrap();
    let args = ["index-pack", "--stdin", "--fix-thin"];
    let installed = try_git(client.path(), &args, &sent);
    let installed = installed.unwrap_or_else(|| panic!("{step}: the client lacks a delta base"));
    let lacked = wanted - &stored(client.path());
    assert!(lacked.is_empty(), "{step}: the client lacks {lacked:?}");
    // Git appends the bases to the pack, which then counts them too.
    let name = String::from_utf8(installed).unwrap();
    let name = name.trim_end().rsplit('\t').next().unwrap();
    let index = format!("objects/pack/pack-{name}.idx");
    let listed = git(client.path(), &["verify-pack", "-v", &index], b"");
    let sent = pack.object_count() as usize;
    assert_order(&String::from_utf8(listed).unwrap(), sent, step);
    let path = client.path().join(index).with_extension("pack");
    let installed = std::fs::read(path).unwrap();
    let count = u32::from_be_bytes(installed[8..12].try_into().unwrap());
    count as usize - sent
}

/// Check where the first `sent` entries of a pack that Git lists stand. Behind them are
/// the bases that the client had.
///
/// A client can have any object of a response already. Git before 2.50 then fails on a
/// delta that stands before its base, if the chain of that base leaves the response.
fn assert_order(listed: &str, sent: usize, step: &str) {
    let entries = listed.lines().map(|line| line.split_whitespace());
    let entries = entries.map(Iterator::collect::<Vec<_>>);
    let entries = entries.take_while(|entry| entry[0].len() == 40);
    let entries = entries.collect::<Vec<_>>();
    let places = entries.iter().enumerate().map(|(at, entry)| (entry[0], at));
    let places = places.collect::<BTreeMap<_, _>>();
    let bases = entries.iter().map(|entry| Some(places[*entry.get(6)?]));
    let bases = bases.collect::<Vec<_>>();
    for (at, base) in bases.iter().enumerate() {
        let mut chain = std::iter::successors(*base, |at| bases[*at]);
        let leaves = chain.any(|at| at >= sent);
        let is_early = base.is_some_and(|base| at < base && base < sent);
        assert!(
            !(leaves && is_early),
            "{step}: entry {at} stands before its base"
        );
    }
}

/// Open what the origin shows by itself, without the pushes that it lacks.
async fn open_origin(session: &Session) -> CapsuleRepositoryView {
    open_stored(&session.layout).await
}

async fn open_stored(layout: &StoreLayout<Store>) -> CapsuleRepositoryView {
    let root = crab_write::capsule_protocol::open_root(layout);
    let root = root.await.unwrap();
    let origin = CapsuleRepositoryCapture::capture(layout.clone(), root, None);
    origin.await.unwrap().git_view(LIMITS).await.unwrap()
}

/// A server that has nothing but the origin must read all that its refs reach.
async fn assert_readable(session: &Session, developer: &Developer, step: &str) {
    let origin = open_origin(session).await;
    let tips = origin.refs().values();
    let tips = tips.map(|tip| ObjectId::from_hex(tip.as_bytes()).unwrap());
    let objects = developer.closure(&tips.collect::<Vec<_>>());
    let objects = objects.into_iter().collect::<Vec<_>>();
    if objects.is_empty() {
        return;
    }
    let runtime = Arc::new(RemoteGitRuntime::default());
    let repository = repository(&session.layout, &runtime, &origin).await;
    let cancel = CancellationToken::new();
    let operation = repository.operation(OperationKind::Content, &cancel);
    let operation = operation.await.unwrap();
    // This verifies each object against its ID.
    let read = operation.read_objects(&objects).await;
    if let Err(error) = operation.finish(read).await {
        panic!("{step}: {error:?}");
    }
    runtime.shutdown().await;
}

/// The origin must show the same state, whatever runs it holds the pushes in.
async fn assert_origin(session: &Session, step: &str) {
    let origin = open_origin(session).await;
    let view = session.open().await;
    // This names the root, refs, transactions and packs.
    assert_eq!(
        origin.git_snapshot().unwrap(),
        view.git_snapshot().unwrap(),
        "{step}"
    );
    let index = origin.git_visibility_index().await.unwrap().ref_closures();
    let shown = view.git_visibility_index().await.unwrap().ref_closures();
    assert_eq!(index, shown, "{step}");
}

/// Ends the owner's process right before one of its writes.
struct Crash(AtomicUsize);

impl StorageObserver for Crash {
    fn started(&self, operation: StorageOperation) {
        if operation == StorageOperation::Put {
            let left = self.0.fetch_sub(1, Ordering::Relaxed);
            assert_ne!(left, 0, "the process ends before this write");
        }
    }

    fn finished(&self, _observation: StorageObservation) {}
}

/// Push and fetch random history. Also returns how many refs built on the tip of
/// another one.
async fn random_pushes(seed: u64, steps: usize) -> (usize, Fetched) {
    let names = [
        MAIN,
        "refs/heads/feature",
        "refs/heads/fix",
        "refs/heads/release",
        "refs/tags/v1",
        "refs/tags/v2",
    ];
    let mut developer = Developer::new(seed);
    let crash = Arc::new(Crash(AtomicUsize::new(usize::MAX)));
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()))
        .with_storage_observer(crash.clone());
    let mut session = Session::new(store).await;
    if seed.is_multiple_of(4) {
        // A search for known tips asks only some refs. These names come first.
        let first = developer.commit(Vec::new());
        let updates = (0..15).map(|number| RefUpdate {
            name: format!("refs/heads/a{number}"),
            old: None,
            new: Some(first),
        });
        let updates = updates.collect();
        session.push(developer.directory.path(), updates).await;
    }
    let mut tips = BTreeMap::new();
    if seed % 4 == 1 {
        // The push of a long branch also tells what each of its commits added.
        let mut tip = developer.commit(Vec::new());
        for _ in 0..6 {
            let side = developer.random.pick(&developer.commits);
            let side = developer.commit(vec![side]);
            tip = developer.grow(tip);
            tip = developer.commit(vec![tip, side]);
        }
        let main = RefUpdate {
            name: MAIN.to_owned(),
            old: None,
            new: Some(tip),
        };
        session.push(developer.directory.path(), vec![main]).await;
        assert!(session.history.is_some());
        tips.insert(MAIN.to_owned(), tip);
    }
    let mut fetched = Fetched::default();
    for step in 0..steps {
        let step = format!("seed {seed}, step {step}");
        let mut updates = BTreeMap::new();
        // Refs of one push can build on each other.
        let moves = match developer.random.below(8) {
            0 => 2 * names.len(),
            1..=3 => 2,
            _ => 1,
        };
        for _ in 0..moves {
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
        session.borrows = developer.random.below(5) > 0;
        session.push(developer.directory.path(), updates).await;
        let view = session.view.clone();
        assert_view(&session, &developer, &step).await;
        for _ in 0..setting("FETCHES", 2) {
            let fetch = assert_fetch(&session, &mut developer, &step).await;
            fetched.planned += fetch.planned;
            fetched.stock += fetch.stock;
            fetched.bases += fetch.bases;
        }
        // Continue from views of different ages.
        session.view = view.filter(|_| developer.random.below(6) > 0);
        match developer.random.below(16) {
            0 => session.checkpoint().await,
            // The origin has only some pushes, and then a checkpoint of those.
            6..=8 => {
                let count = developer.random.below(session.waiting.len() + 1);
                session.install_first(count).await;
                let origin = open_origin(&session).await;
                assert_closures(&origin, &developer, &format!("{step}, {count} installed")).await;
                if developer.random.below(3) > 0 {
                    session.checkpoint_origin().await;
                    assert_view(&session, &developer, &format!("{step}, checkpoint")).await;
                }
            }
            // Another owner takes over in the middle of an installation.
            9 => {
                let writes = developer.random.below(2 * session.waiting.len() + 2);
                crash.0.store(writes, Ordering::Relaxed);
                let entries = session.waiting.iter().map(|logged| LogEntry {
                    accepted: &logged.accepted,
                    leaf: Some(&logged.leaf),
                });
                let entries = entries.collect::<Vec<_>>();
                let root = session.capture.root_snapshot().record().root();
                let mut installed = InstalledHeads::default();
                let limit = OriginWrites::default();
                let work = install_logged(&session.layout, root, &entries, &mut installed, &limit);
                let _ = AssertUnwindSafe(work).catch_unwind().await;
                crash.0.store(usize::MAX, Ordering::Relaxed);
                let crashed = format!("{step}, {writes} writes");
                let origin = open_origin(&session).await;
                assert_closures(&origin, &developer, &crashed).await;
                assert_readable(&session, &developer, &crashed).await;
                // Maintenance can run while the owner installs pushes.
                if developer.random.below(2) == 0 {
                    maintain(&session.layout, None).await;
                    assert_readable(&session, &developer, &crashed).await;
                }
                session.installed = InstalledHeads::default();
                session.history = None;
                session.install().await;
                session.rebase().await;
                assert_origin(&session, &step).await;
                assert_readable(&session, &developer, &step).await;
            }
            2..=4 => {
                session.install().await;
                assert_origin(&session, &step).await;
            }
            5 => {
                let previous = session.view.clone();
                session.rebase().await;
                // Its leaves are not those of the new capture, so it supplies nothing.
                if developer.random.below(2) == 0 {
                    session.view = previous;
                }
            }
            1 => {
                session.install().await;
                let root = session.capture.root_snapshot().clone();
                let head = root.record().root().head().to_owned();
                let next = developer.random.pick(&names[..4]);
                if next != head {
                    crab_write::capsule_protocol::retarget_head(&session.layout, root, &head, next)
                        .await
                        .unwrap();
                    session.rebase().await;
                }
            }
            _ => {}
        }
    }
    let end = format!("seed {seed}, end");
    assert_view(&session, &developer, &end).await;
    session.install().await;
    assert_origin(&session, &end).await;
    session.runtime.shutdown().await;
    (session.borrowed, fetched)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_continued_view_equals_a_fresh_one_and_git_itself() {
    let steps = setting("STEPS", 24);
    let first = setting("SEED", 1) as u64;
    let histories = (first..first + setting("SEEDS", 4) as u64)
        .map(|seed| tokio::spawn(random_pushes(seed, steps)))
        .collect::<Vec<_>>();
    let count = histories.len();
    let (mut borrowed, mut fetched) = (0, Fetched::default());
    for history in histories {
        let (refs, fetches) = history.await.unwrap();
        borrowed += refs;
        fetched.planned += fetches.planned;
        fetched.stock += fetches.stock;
        fetched.bases += fetches.bases;
    }
    println!("{borrowed} of the refs in {count} histories built on another one");
    assert!(borrowed >= count);
    let Fetched {
        planned,
        stock,
        bases,
    } = fetched;
    println!("fetches send {planned} objects, and Git itself sends {stock}");
    assert!(planned * 20 < stock * 21);
    println!("their deltas build on {bases} objects of the clients");
    assert!(bases > 0);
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
    // Observe reads of accepted leaves too, which cost a push time as well.
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()))
        .with_pending_objects(PendingObjects::default())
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

/// Plan a clone, or a fetch of the default branch's client. Returns the number of
/// objects that it brings, with the storage reads and bytes that the plan took.
async fn plan_fetch(
    session: &Session,
    reads: &Reads,
    want: ObjectId,
    haves: &[ObjectId],
) -> (usize, usize, u64) {
    let cancel = CancellationToken::new();
    let view = session.open().await;
    let repository = session.repository(&view).await;
    let VisibilityReconciliation::Paged(closures) = view.git_visibility().await.unwrap() else {
        panic!("a Git view reads its closures by page");
    };
    reads.0.lock().unwrap().clear();
    let refs = repository.refs();
    let mut negotiation = FetchNegotiation::open(&closures, refs, &[want], haves, &cancel)
        .await
        .unwrap();
    let is_ready = negotiation.is_ready().await.unwrap();
    assert_eq!(is_ready, !haves.is_empty());
    let request = UploadPackRequest {
        wants: vec![want],
        haves: haves.to_vec(),
        include_tags: true,
        ..UploadPackRequest::default()
    };
    let selection = negotiation.plan(&repository, &request).await.unwrap();
    let Some(FetchSelection::Planned(plan)) = selection else {
        panic!("a short history needs no native Git");
    };
    let read = std::mem::take(&mut *reads.0.lock().unwrap());
    let bytes = read.iter().map(|(_, bytes)| bytes).sum();
    (plan.object_ids.len(), read.len(), bytes)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fetch_reads_only_what_its_client_lacks() {
    let directory = tempfile::tempdir().unwrap();
    let (base, commits) = history(directory.path(), 2_000, 2, 16);
    let commits = commits
        .as_chunks()
        .0
        .iter()
        .map(|&[main, topic]| (main, topic));
    let (main, topic): (Vec<_>, Vec<_>) = commits.unzip();
    let reads = Arc::new(Reads::default());
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()))
        .with_pending_objects(PendingObjects::default())
        .with_storage_observer(reads.clone());
    let mut session = Session::new(store).await;
    let push = async |session: &mut Session, name: &str, old, new| {
        let name = name.to_owned();
        let new = Some(new);
        let update = RefUpdate { name, old, new };
        session.push(directory.path(), vec![update]).await;
    };
    let mut old = None;
    for new in std::iter::once(base).chain(main[..4].iter().copied()) {
        push(&mut session, MAIN, old, new).await;
        old = Some(new);
    }
    session.checkpoint().await;
    for new in &main[4..] {
        push(&mut session, MAIN, old, *new).await;
        old = Some(*new);
    }
    push(&mut session, "refs/heads/topic", None, topic[1]).await;
    let tip = main[7];

    // One commit with its three trees and its file. The view's leaves tell it.
    let last = plan_fetch(&session, &reads, tip, &[main[6]]).await;
    assert_eq!(last, (5, 0, 0));
    // The client goes back in its history until it names a commit of the new branch.
    let new_branch = plan_fetch(&session, &reads, topic[1], &[tip, base]).await;
    assert_eq!(new_branch, (10, 0, 0));
    // The checkpoint recorded the client's older tip. The pushes since read those pages.
    let older = plan_fetch(&session, &reads, tip, &[main[1]]).await;
    assert_eq!(older, (30, 0, 0));
    // No recorded change leads from one checkpoint closure to another.
    session.checkpoint().await;
    let haves = [tip, base];
    let (objects, requests, bytes) = plan_fetch(&session, &reads, topic[1], &haves).await;
    println!("branch in a checkpoint: {requests} requests, {bytes} bytes");
    assert_eq!(objects, 10);
    // One request for a small tree costs less than several for some of its pages.
    assert!(requests <= 8 && bytes < 320 * 1024);
    session.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fetch_leaves_out_what_its_client_has_of_one_push() {
    let directory = tempfile::tempdir().unwrap();
    let (base, commits) = history(directory.path(), 200, 1, 12);
    let reads = Arc::new(Reads::default());
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()))
        .with_storage_observer(reads.clone());
    let mut session = Session::new(store).await;
    let mut old = None;
    for new in [base, commits[11]] {
        let name = MAIN.to_owned();
        let new = Some(new);
        let update = RefUpdate { name, old, new };
        session.push(directory.path(), vec![update]).await;
        old = new;
    }
    // Git names the newest commits of the client first, here back to the only recorded one.
    let haves = commits[..10].iter().rev().chain([&base]);
    let haves = haves.copied().collect::<Vec<_>>();
    let (objects, ..) = plan_fetch(&session, &reads, commits[11], &haves).await;
    // Two commits, each with its three trees and its file.
    assert_eq!(objects, 10);
    session.runtime.shutdown().await;
}

/// The commits that a clone makes shallow, and all objects that it gets.
type Cloned = (BTreeSet<ObjectId>, BTreeSet<ObjectId>);

/// Clone `main` from Git itself.
fn stock_clone(server: &Path, depth: Option<u32>, filter: Option<&str>) -> Cloned {
    let client = tempfile::tempdir().unwrap();
    let depth = depth.map(|depth| format!("--depth={depth}"));
    let filter = filter.map(|filter| format!("--filter={filter}"));
    let url = format!("file://{}", server.display());
    let mut args = vec!["clone", "--quiet", "--bare", "--no-tags", "--single-branch"];
    args.extend(["--branch", "main"]);
    args.extend(depth.iter().chain(&filter).map(String::as_str));
    args.extend([&*url, client.path().to_str().unwrap()]);
    git(server, &args, b"");
    let shallow = std::fs::read(client.path().join("shallow")).unwrap_or_default();
    (object_ids(&shallow), stored(client.path()))
}

fn stored(client: &Path) -> BTreeSet<ObjectId> {
    let format = "--batch-check=%(objectname)";
    object_ids(&git(
        client,
        &["cat-file", "--batch-all-objects", format],
        b"",
    ))
}

/// Every kind of clone must get what Git sends, from both of the server's own plans and
/// from native Git. So must a client without blobs that has only `older`.
async fn assert_clones(session: &Session, server: &Path, older: ObjectId, tip: ObjectId) {
    let cancel = CancellationToken::new();
    let view = session.open().await;
    let repository = session.repository(&view).await;
    assert!(repository.tells_object_kinds());
    let visibility = view.git_visibility_index().await.unwrap();
    let names = [MAIN.to_owned()];
    let plans = async |request: &UploadPackRequest| {
        let paged = planned(&repository, &view, request).await;
        let complete = plan_upload_pack(&repository, &visibility, &names, request, &cancel);
        [paged, complete.await.unwrap()]
    };
    let received = |pack: &GeneratedPack| {
        let client = tempfile::tempdir().unwrap();
        git(client.path(), &["init", "--bare", "--quiet", "."], b"");
        let pack = std::fs::read(pack.path()).unwrap();
        let installed = try_git(client.path(), &["index-pack", "--stdin"], &pack);
        installed.map(|_| stored(client.path()))
    };
    for (depth, filter) in [
        (None, None),
        (Some(1), None),
        (Some(3), None),
        (None, Some("blob:none")),
        (None, Some("tree:0")),
        (None, Some("blob:limit=1k")),
        (Some(1), Some("blob:none")),
    ] {
        let (shallow, objects) = stock_clone(server, depth, filter);
        let request = UploadPackRequest {
            wants: vec![tip],
            deepen: depth,
            filter: parsed(filter),
            ..UploadPackRequest::default()
        };
        for plan in plans(&request).await {
            let pack = repository.generate_pack(&plan.object_ids, &cancel);
            let pack = pack.await.unwrap();
            let boundary = plan.shallow.into_iter().collect::<BTreeSet<_>>();
            assert!(
                boundary == shallow && received(&pack).as_ref() == Some(&objects),
                "planned clone with depth {depth:?} and filter {filter:?}"
            );
        }
        let fetch = NativeFetch {
            wants: vec![tip],
            deepen: depth,
            filter: filter.map(str::to_owned),
            ..NativeFetch::default()
        };
        let pack = repository.generate_native_fetch_pack(&fetch, &cancel);
        let pack = pack.await.unwrap();
        let boundary = pack.shallow_boundary().iter().copied();
        assert!(
            boundary.collect::<BTreeSet<_>>() == shallow && received(&pack) == Some(objects),
            "native clone with depth {depth:?} and filter {filter:?}"
        );
    }
    let request = UploadPackRequest {
        wants: vec![tip],
        haves: vec![older],
        filter: UploadPackFilter::BlobNone,
        ..UploadPackRequest::default()
    };
    let filter = Some("blob:none");
    let wanted = missing(server, [&tip], &[], filter);
    for plan in plans(&request).await {
        let pack = generate(&repository, &plan).await;
        receive(server, filter, &[older], &pack, &wanted, "without blobs");
    }
}

/// Commit edits of one line in a large file, beside `files` small ones.
fn edit_history(
    directory: &Path,
    files: usize,
    edits: impl IntoIterator<Item = usize>,
) -> Vec<ObjectId> {
    let line = |number: usize| blake3::hash(&number.to_le_bytes()).to_hex().to_string();
    let mut lines = (0..1_000).map(line).collect::<Vec<_>>();
    let mut stream = String::new();
    for (number, edit) in edits.into_iter().enumerate() {
        let (mark, written) = (number + 1, person(number));
        stream.push_str(&format!("commit {MAIN}\nmark :{mark}\n"));
        stream.push_str(&format!("committer {written}\ndata 4\nedit\n"));
        lines[500] = line(1_000 + edit);
        let content = lines.join("\n");
        let size = content.len();
        stream.push_str(&format!("M 100644 inline large\ndata {size}\n{content}\n"));
        for file in (0..files).filter(|_| number == 0) {
            stream.push_str(&format!("M 100644 inline file-{file:03}\ndata 4\nsame\n"));
        }
    }
    import(directory, stream.as_bytes())
}

#[tokio::test(flavor = "multi_thread")]
async fn clones_right_after_small_pushes_get_what_git_sends() {
    // Where there is no other file, a push that edits the large one holds exactly what a
    // shallow clone gets.
    for files in [0, 300] {
        let directory = tempfile::tempdir().unwrap();
        // The fourth commit takes back the third one.
        let commits = edit_history(directory.path(), files, [0, 1, 2, 1, 3, 4, 5]);
        let allow = ["config", "uploadpack.allowFilter", "true"];
        git(directory.path(), &allow, b"");
        let mut session =
            Session::new(Store::new(Arc::new(object_store::memory::InMemory::new()))).await;
        let mut old = None;
        for (push, new) in commits.iter().copied().enumerate() {
            let name = MAIN.to_owned();
            let new = Some(new);
            let update = RefUpdate { name, old, new };
            session.push(directory.path(), vec![update]).await;
            old = new;
            if push == 3 {
                session.checkpoint().await;
            }
        }
        let view = session.open().await;
        let pushes = view.capsule_run_sources().iter();
        let pushes = pushes.flat_map(|source| source.members());
        let thin = pushes.filter(|push| !push.external_delta_bases().is_empty());
        assert_eq!(thin.count(), 3);

        let (older, tip) = (commits[1], commits[6]);
        assert_clones(&session, directory.path(), older, tip).await;
        session.install().await;
        session.rebase().await;
        assert_clones(&session, directory.path(), older, tip).await;
        session.checkpoint().await;
        assert_clones(&session, directory.path(), older, tip).await;
        session.runtime.shutdown().await;
    }
}

/// Push many versions of a file one by one, from a client that sends deltas of up to
/// `depth`. Then fetch all but the first one as new deltas, and as they are stored.
/// Returns the sizes of these packs, and how many objects of the client they build on.
async fn fetch_many_pushes(depth: usize) -> Vec<[(u64, usize); 2]> {
    const PUSHES: usize = 40;
    let directory = tempfile::tempdir().unwrap();
    let commits = edit_history(directory.path(), 300, 0..=PUSHES);
    let args = ["config", "pack.depth", &depth.to_string()];
    git(directory.path(), &args, b"");
    let mut session =
        Session::new(Store::new(Arc::new(object_store::memory::InMemory::new()))).await;
    let mut old = None;
    for new in commits.iter().copied().map(Some) {
        let name = MAIN.to_owned();
        let update = RefUpdate { name, old, new };
        session.push(directory.path(), vec![update]).await;
        old = new;
    }
    let (client, tip) = (commits[0], commits[PUSHES]);
    let wanted = missing(directory.path(), [&tip], &[], None);
    let request = UploadPackRequest {
        wants: vec![tip],
        haves: vec![client],
        ..UploadPackRequest::default()
    };
    let mut fetched = Vec::new();
    for is_merged in [false, true] {
        if is_merged {
            session.checkpoint().await;
        }
        let view = session.open().await;
        let repository = session.repository(&view).await;
        let plan = planned(&repository, &view, &request).await;
        // Each commit has its own directory and file.
        assert_eq!(plan.object_ids.len(), 3 * PUSHES);
        let related = generate(&repository, &plan).await;
        let versions = Vec::new();
        let stored = generate(&repository, &PackPlan { versions, ..plan }).await;
        fetched.push([related, stored].map(|pack| {
            let step = "a client that lacks many pushes";
            let bases = receive(directory.path(), None, &[client], &pack, &wanted, step);
            (pack.size(), bases)
        }));
    }
    session.runtime.shutdown().await;
    println!("bytes and bases of related and stored entries: {fetched:?}");
    fetched
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fetch_builds_whole_versions_on_each_other() {
    for [related, stored] in fetch_many_pushes(0).await {
        assert!(20 * related.0 < stored.0);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fetch_of_many_pushes_builds_on_no_object_of_its_client() {
    for [related, stored] in fetch_many_pushes(50).await {
        // As stored, one version of the directory and one of the file need the client's.
        assert_eq!((related.1, stored.1), (0, 2));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fetch_of_large_directories_shares_its_memory() {
    const COMMITS: usize = 64;
    let directory = tempfile::tempdir().unwrap();
    let mut stream = format!("commit {MAIN}\nmark :1\ncommitter {PERSON}\ndata 4\nbase\n");
    for file in 0..4_000 {
        stream.push_str(&format!("M 100644 inline file-{file:06}\ndata 4\nsame\n"));
    }
    for commit in 0..COMMITS {
        let mark = commit + 2;
        stream.push_str(&format!(
            "commit {MAIN}\nmark :{mark}\ncommitter {PERSON}\n"
        ));
        let content = format!("content {commit:06}");
        let size = content.len();
        stream.push_str(&format!(
            "data 4\nnext\nM 100644 inline file-{commit:06}\ndata {size}\n{content}\n"
        ));
    }
    let commits = import(directory.path(), stream.as_bytes());
    let (base, tip) = (commits[0], commits[COMMITS]);
    let reads = Arc::new(Reads::default());
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()))
        .with_storage_observer(reads.clone());
    let mut session = Session::new(store).await;
    let create = RefUpdate {
        name: MAIN.to_owned(),
        old: None,
        new: Some(tip),
    };
    session.push(directory.path(), vec![create]).await;
    // The directories that the plan compares have 8 MB together.
    let memory = session.runtime.snapshot().await.resident_capacity_bytes;
    let others = session.runtime.reserve_bytes(memory - 4 * 1024 * 1024);
    let _others = others.await.unwrap();
    let (objects, ..) = plan_fetch(&session, &reads, tip, &[base]).await;
    // Each commit has its own directory and file.
    assert_eq!(objects, 3 * COMMITS);
    session.runtime.shutdown().await;
}

/// A look at recorded changes can only make the response smaller.
#[tokio::test(flavor = "multi_thread")]
async fn a_fetch_of_recorded_changes_waits_for_no_memory() {
    const COMMITS: usize = 40;
    let directory = tempfile::tempdir().unwrap();
    let (base, commits) = history(directory.path(), 200, 1, COMMITS);
    let tip = commits[COMMITS - 1];
    let reads = Arc::new(Reads::default());
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()))
        .with_storage_observer(reads.clone());
    let mut session = Session::new(store).await;
    let mut old = None;
    for new in [base, tip].map(Some) {
        let name = MAIN.to_owned();
        let update = RefUpdate { name, old, new };
        session.push(directory.path(), vec![update]).await;
        old = new;
    }
    // The caches give way to other reads, and what the session itself keeps does not.
    let runtime = &session.runtime;
    let memory = runtime.snapshot().await.resident_capacity_bytes;
    assert!(runtime.reserve_bytes(memory).await.is_err());
    let free = memory - runtime.snapshot().await.resident_bytes;
    let _others = runtime.reserve_bytes(free).await.unwrap();
    let (objects, ..) = plan_fetch(&session, &reads, tip, &[base]).await;
    // Each commit has its own three trees and file.
    assert_eq!(objects, 5 * COMMITS);
    session.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fetch_brings_the_files_that_reverted_states_share() {
    const COMMITS: usize = 8;
    // The IDs of the commits decide which of them the plan looks at first.
    for history in 0..8 {
        let directory = tempfile::tempdir().unwrap();
        let mut stream = format!("commit {MAIN}\nmark :1\ncommitter {PERSON}\ndata 1\n{history}\n");
        stream.push_str("M 100644 inline base\ndata 4\nbase\n");
        for commit in 0..COMMITS {
            let mark = commit + 2;
            stream.push_str(&format!(
                "commit {MAIN}\nmark :{mark}\ncommitter {PERSON}\n"
            ));
            stream.push_str("data 4\nnext\nM 100644 inline d/kept\ndata 4\nkept\n");
            // Every second commit takes back the one before it.
            let state = commit % 2;
            stream.push_str(&format!("M 100644 inline d/state\ndata 1\n{state}\n"));
        }
        let commits = import(directory.path(), stream.as_bytes());
        let (base, tip) = (commits[0], commits[COMMITS]);
        let reads = Arc::new(Reads::default());
        let store = Store::new(Arc::new(object_store::memory::InMemory::new()))
            .with_storage_observer(reads.clone());
        let mut session = Session::new(store).await;
        let create = RefUpdate {
            name: MAIN.to_owned(),
            old: None,
            new: Some(tip),
        };
        session.push(directory.path(), vec![create]).await;
        // Nothing recorded the client's commit, so the plan walks back to it.
        let (objects, ..) = plan_fetch(&session, &reads, tip, &[base]).await;
        // Two states of both trees, and three files.
        assert_eq!(objects, COMMITS + 4 + 3);
        session.runtime.shutdown().await;
    }
}

/// Store a branch, and another one that ends at the commit of a client. No recorded
/// change leads from one to the other, so a fetch has to compare them.
async fn fall_behind(directory: &Path, client: ObjectId, tip: ObjectId) -> (Session, Arc<Reads>) {
    let reads = Arc::new(Reads::default());
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()))
        .with_storage_observer(reads.clone());
    let mut session = Session::new(store).await;
    let updates = vec![created("refs/heads/client", client), created(MAIN, tip)];
    session.push(directory, updates).await;
    session.checkpoint().await;
    (session, reads)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_client_that_lacks_more_than_a_thousand_commits_needs_no_native_git() {
    const COMMITS: usize = 1_200;
    let directory = tempfile::tempdir().unwrap();
    let directory = directory.path();
    let (_, commits) = history(directory, 200, 1, COMMITS);
    let tip = commits[COMMITS - 1];
    let (session, reads) = fall_behind(directory, commits[9], tip).await;
    // What the first client has, a closure tells. The second one has a commit more.
    for client in &commits[9..=10] {
        let (objects, requests, bytes) = plan_fetch(&session, &reads, tip, &[*client]).await;
        println!("{objects} objects: {requests} requests, {bytes} bytes");
        assert_eq!(objects, missing(directory, [&tip], &[*client], None).len());
    }
    session.runtime.shutdown().await;
}

/// The dates of commits tell a fetch where the history of its client can begin.
#[tokio::test(flavor = "multi_thread")]
async fn a_fetch_finds_what_its_client_has_despite_a_wrong_date() {
    const COMMITS: usize = 600;
    let directory = tempfile::tempdir().unwrap();
    let directory = directory.path();
    let (_, commits) = history(directory, 200, 1, COMMITS);
    let last = commits[COMMITS - 1];
    // Both branches begin with a commit that seems older than all of these.
    let change = "M 100644 inline fix\ndata 3\nfix\n";
    let client = branch_off(directory, "client", last, change).new.unwrap();
    let change = "M 100644 inline topic\ndata 5\ntopic\n";
    let tip = branch_off(directory, "topic", last, change).new.unwrap();
    let (session, reads) = fall_behind(directory, client, tip).await;
    let (objects, ..) = plan_fetch(&session, &reads, tip, &[client, last]).await;
    // The commit, its root and its file.
    assert_eq!(objects, 3);
    session.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fetch_neither_reads_nor_sends_a_directory_that_only_moved() {
    let directory = tempfile::tempdir().unwrap();
    let directory = directory.path();
    let mut stream = format!("commit {MAIN}\nmark :1\ncommitter {PERSON}\ndata 4\nbase\n");
    // The names alone take 128 KB, however well they are compressed.
    for file in 0..4_000_usize {
        let name = blake3::hash(&file.to_le_bytes()).to_hex();
        stream.push_str(&format!("M 100644 inline old/{name}\ndata 4\nsame\n"));
    }
    stream.push_str(&format!("commit {MAIN}\nmark :2\ncommitter {PERSON}\n"));
    stream.push_str("data 4\nmove\nR old new/place\n");
    let commits = import(directory, stream.as_bytes());
    let (client, tip) = (commits[0], commits[1]);
    let (session, reads) = fall_behind(directory, client, tip).await;
    let (objects, _, bytes) = plan_fetch(&session, &reads, tip, &[client]).await;
    // The commit, its root and the directory `new`.
    assert!(objects == 3 && bytes < 64 * 1024, "{objects}, {bytes}");
    session.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fetch_leaves_out_a_file_that_its_client_has_from_another_branch() {
    let directory = tempfile::tempdir().unwrap();
    let directory = directory.path();
    let (base, _) = history(directory, 10, 1, 1);
    let fix = "M 100644 inline fix\ndata 3\nfix\n";
    let backport = format!("{fix}M 100644 inline version\ndata 3\n1.1\n");
    let release = branch_off(directory, "release", base, &backport);
    let main = branch_off(directory, "main", base, fix);
    let (client, tip) = (release.new.unwrap(), main.new.unwrap());
    let (session, reads) = fall_behind(directory, client, tip).await;
    let (objects, ..) = plan_fetch(&session, &reads, tip, &[client, base]).await;
    // Only the commit and its root are new.
    assert_eq!(objects, 2);
    session.runtime.shutdown().await;
}

fn writes(reads: &Reads) -> Vec<(StorageOperation, u64)> {
    let mut requests = std::mem::take(&mut *reads.0.lock().unwrap());
    requests.retain(|(operation, _)| *operation == StorageOperation::Put);
    requests
}

#[tokio::test(flavor = "multi_thread")]
async fn a_busy_branch_costs_the_origin_two_writes_for_many_pushes() {
    /// As many publications as one run holds.
    const PUSHES: usize = 64;
    let directory = tempfile::tempdir().unwrap();
    let (base, commits) = history(directory.path(), 2_000, 1, PUSHES);
    let reads = Arc::new(Reads::default());
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()))
        .with_storage_observer(reads.clone());
    let mut session = Session::new(store).await;
    let mut old = None;
    for new in std::iter::once(base).chain(commits) {
        let name = MAIN.to_owned();
        let new = Some(new);
        let update = RefUpdate { name, old, new };
        session.push(directory.path(), vec![update]).await;
        if old.is_none() {
            session.checkpoint().await;
            writes(&reads);
        }
        old = new;
    }
    // Nothing of a logged push waits for the origin.
    assert_eq!(writes(&reads), []);
    let leaves = session.waiting.iter();
    let leaves: u64 = leaves.map(|w| w.leaf.bytes().len() as u64).sum();
    session.install().await;
    assert_eq!(writes(&reads).len(), 2);
    assert_origin(&session, "one run").await;
    session.rebase().await;
    let view = session.open().await;
    let [run] = view.capsule_run_pointers() else {
        panic!("expected one run");
    };
    println!(
        "{PUSHES} leaves of {leaves} bytes share a run of {}",
        run.size()
    );
    // Maintenance and clones read runs up to this size with one request.
    assert!(run.size() <= 1024 * 1024 && run.size() < leaves * 5 / 4);
    session.checkpoint().await;
    assert_origin(&session, "checkpoint").await;
    session.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_checkpoint_takes_more_pushes_of_a_branch_than_one_run_holds() {
    const PUSHES: usize = MAX_CAPSULES_PER_RUN + 8;
    let directory = tempfile::tempdir().unwrap();
    let (base, commits) = history(directory.path(), 10, 1, PUSHES);
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
    let mut session = Session::new(store).await;
    let mut old = None;
    for (push, new) in std::iter::once(base).chain(commits).enumerate() {
        let name = MAIN.to_owned();
        let new = Some(new);
        let update = RefUpdate { name, old, new };
        session.push(directory.path(), vec![update]).await;
        match push {
            0 => session.checkpoint().await,
            _ if push % 64 == 0 => session.install().await,
            _ => {}
        }
        old = new;
    }
    session.install().await;
    let count = async || open_origin(&session).await.ref_capsule_count(MAIN);
    assert_eq!(count().await as usize, PUSHES);
    assert_origin(&session, "log").await;
    maintain(&session.layout, None).await;
    session.rebase().await;
    let count = async || open_origin(&session).await.ref_capsule_count(MAIN);
    assert_eq!(count().await, 0);
    assert_origin(&session, "checkpoint").await;
    session.runtime.shutdown().await;
}

/// How long each read of a distant bucket takes.
const DISTANCE: Duration = Duration::from_millis(20);

/// Use the origin as a new process does that is far away from it. Returns what `work`
/// returns, the number of its reads, and how many of them follow one another at most.
///
/// The clock moves only while `work` waits for a read.
fn from_afar<T: Send>(
    session: &Session,
    bucket: Arc<dyn ObjectStore>,
    work: impl AsyncFnOnce(StoreLayout<Store>) -> T + Send,
) -> (T, usize, u128) {
    let config = ThrottleConfig {
        wait_get_per_call: DISTANCE,
        wait_list_per_call: DISTANCE,
        ..ThrottleConfig::default()
    };
    let reads = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&reads);
    let store = Store::new(Arc::new(ThrottledStore::new(bucket, config)))
        .with_read_request_observer(Arc::new(move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
        }));
    let layout = StoreLayout::new(store, session.layout.repo_prefix().to_owned());
    let run = || {
        let mut runtime = tokio::runtime::Builder::new_current_thread();
        let runtime = runtime.enable_all().start_paused(true).build().unwrap();
        runtime.block_on(async {
            let started = tokio::time::Instant::now();
            let result = work(layout).await;
            let waited = started.elapsed().as_millis();
            (result, waited / DISTANCE.as_millis())
        })
    };
    let (result, rounds) = std::thread::scope(|threads| threads.spawn(run).join().unwrap());
    (result, reads.load(Ordering::SeqCst), rounds)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_process_reads_a_history_that_branches_share_once() {
    const PUSHES: usize = 24;
    const BRANCHES: usize = 8;
    let directory = tempfile::tempdir().unwrap();
    let (base, commits) = history(directory.path(), 200, 1, PUSHES);
    let [alone, together] = [1, BRANCHES].map(|branches| {
        let commits = std::iter::once(base).chain(commits.clone());
        let directory = directory.path();
        async move {
            let bucket: Arc<dyn ObjectStore> = Arc::new(object_store::memory::InMemory::new());
            let mut session = Session::new(Store::new(Arc::clone(&bucket))).await;
            let mut old = None;
            for new in commits.map(Some) {
                let updates = (0..branches).map(|branch| RefUpdate {
                    name: format!("refs/heads/b{branch}"),
                    old,
                    new,
                });
                session.push(directory, updates.collect()).await;
                // Each push gets a stored run of its own.
                session.install().await;
                old = new;
            }
            let open = async |layout| drop(open_stored(&layout).await);
            let ((), reads, rounds) = from_afar(&session, bucket, open);
            println!("{PUSHES} pushes to {branches} branches: {reads} reads, {rounds} in a row");
            session.runtime.shutdown().await;
            (reads, rounds)
        }
    });
    let (alone, together) = (alone.await, together.await);
    // Each branch has a head of its own.
    assert!(together.0 <= alone.0 + 2 * BRANCHES);
    assert!(together.1 <= alone.1 + 1);
    // A branch names its runs in pages of three, and each page leads to the next.
    assert!(alone.1 <= (PUSHES / 3 + 8) as u128);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_complete_index_reads_the_evidence_of_all_pushes_at_once() {
    const PUSHES: usize = 12;
    let directory = tempfile::tempdir().unwrap();
    let (_, commits) = history(directory.path(), 1_000, 1, PUSHES);
    let bucket: Arc<dyn ObjectStore> = Arc::new(object_store::memory::InMemory::new());
    let mut session = Session::new(Store::new(Arc::clone(&bucket))).await;
    // Each branch then lists its whole history, too much to read when a view opens.
    session.borrows = false;
    for (push, new) in commits.into_iter().enumerate() {
        let create = RefUpdate {
            name: format!("refs/heads/b{push}"),
            old: None,
            new: Some(new),
        };
        session.push(directory.path(), vec![create]).await;
        session.install().await;
    }
    let open = async |layout| drop(open_stored(&layout).await);
    let ((), _, opened) = from_afar(&session, Arc::clone(&bucket), open);
    let list = async |layout| {
        let origin = open_stored(&layout).await;
        origin.git_visibility_index().await.unwrap();
    };
    let ((), _, listed) = from_afar(&session, bucket, list);
    let rounds = listed - opened;
    println!("{PUSHES} new branches take {rounds} rounds to list");
    assert!((1..=4).contains(&rounds));
    session.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_branch_can_return_to_an_earlier_push_within_one_run() {
    let mut developer = Developer::new(7);
    let base = developer.commit(Vec::new());
    let next = developer.commit(vec![base]);
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
    let mut session = Session::new(store).await;
    let mut push = async |name: &str, old, new| {
        let name = name.to_owned();
        let update = RefUpdate { name, old, new };
        session.push(developer.directory.path(), vec![update]).await;
    };
    push(MAIN, None, Some(base)).await;
    let topic = "refs/heads/topic";
    // The client sends the same pack again, because the deletion dropped its objects.
    for _ in 0..3 {
        push(topic, None, Some(next)).await;
        push(topic, Some(next), None).await;
    }
    push(topic, None, Some(next)).await;
    assert_eq!(session.waiting.len(), 8);
    session.install().await;
    assert_origin(&session, "one run").await;
    session.rebase().await;
    assert_view(&session, &developer, "rebased").await;
    session.checkpoint().await;
    assert_view(&session, &developer, "checkpoint").await;
    session.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_branch_can_start_inside_the_history_of_the_last_of_many_branches() {
    let mut developer = Developer::new(7);
    let base = developer.commit(Vec::new());
    let older = developer.commit(vec![base]);
    let newer = developer.commit(vec![older]);
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
    let mut session = Session::new(store).await;
    let create = |name: &str, new| RefUpdate {
        name: name.to_owned(),
        old: None,
        new: Some(new),
    };
    let directory = developer.directory.path();
    session.push(directory, vec![create(MAIN, base)]).await;
    let others = (0..15).map(|number| create(&format!("refs/heads/a{number}"), base));
    let topic = create("refs/heads/topic", newer);
    session
        .push(directory, others.chain([topic]).collect())
        .await;
    // No push recorded this commit, and only the last branch reaches it.
    let again = create("refs/heads/again", older);
    session.push(directory, vec![again]).await;
    assert_view(&session, &developer, "many branches").await;
    session.runtime.shutdown().await;
}

/// Publish `base` as the default branch and each of `tips` as a branch, delete the
/// first of these again, and fold everything into a checkpoint.
///
/// The checkpoint still stores what only the deleted one had. That no ref reaches it, only
/// the closures of all others tell together.
async fn delete_one_of_many_branches(
    directory: &Path,
    base: ObjectId,
    tips: &[ObjectId],
) -> (Session, Arc<Reads>) {
    let reads = Arc::new(Reads::default());
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()))
        .with_storage_observer(reads.clone());
    let mut session = Session::new(store).await;
    let update = |name: String, old, new| RefUpdate { name, old, new };
    let name = |branch| format!("refs/heads/b{branch}");
    let branches = tips.iter().enumerate();
    let branches = branches.map(|(branch, tip)| update(name(branch), None, Some(*tip)));
    let main = update(MAIN.to_owned(), None, Some(base));
    let everything = std::iter::once(main).chain(branches).collect();
    session.push(directory, everything).await;
    let gone = update(name(0), Some(tips[0]), None);
    session.push(directory, vec![gone]).await;
    session.checkpoint().await;
    (session, reads)
}

/// Create a branch whose only commit makes `change` on top of `parent`.
fn branch_off(directory: &Path, name: &str, parent: ObjectId, change: &str) -> RefUpdate {
    let name = format!("refs/heads/{name}");
    let stream =
        format!("commit {name}\ncommitter {PERSON}\ndata 4\nnext\nfrom {parent}\n{change}");
    git(directory, &["fast-import", "--quiet"], stream.as_bytes());
    let tip = git(directory, &["rev-parse", &name], b"");
    created(&name, ObjectId::from_hex(tip.trim_ascii_end()).unwrap())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_a_deleted_branch_had_costs_a_push_no_more_than_a_new_one() {
    const BRANCHES: usize = 100;
    let directory = tempfile::tempdir().unwrap();
    let directory = directory.path();
    let (base, tips) = history(directory, 200, BRANCHES, BRANCHES);
    let (mut session, reads) = delete_one_of_many_branches(directory, base, &tips).await;
    let known = format!("{}:perf/0/000000", tips[0]);
    let known = git(directory, &["rev-parse", &known], b"");
    let known = format!("M 100644 {} file\n", str::from_utf8(&known).unwrap().trim());
    let mut requests = Vec::new();
    for (push, change) in [
        "M 100644 inline file\ndata 5\nfirst\n",
        "M 100644 inline file\ndata 3\nnew\n",
        known.as_str(),
    ]
    .into_iter()
    .enumerate()
    {
        let create = branch_off(directory, &format!("next{push}"), base, change);
        reads.0.lock().unwrap().clear();
        session.push(directory, vec![create]).await;
        requests.push(reads.0.lock().unwrap().len());
    }
    assert!(requests[2] <= requests[1], "{requests:?}");
    session.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_client_that_has_a_deleted_branch_costs_a_fetch_no_more_than_others() {
    const BRANCHES: usize = 100;
    let directory = tempfile::tempdir().unwrap();
    let (base, tips) = history(directory.path(), 200, BRANCHES, BRANCHES);
    let (session, reads) = delete_one_of_many_branches(directory.path(), base, &tips).await;
    let (gone, want) = (tips[0], tips[1]);
    // Its first fetch still reads pages that stay in memory.
    plan_fetch(&session, &reads, want, &[gone, base]).await;
    let again = plan_fetch(&session, &reads, want, &[gone, base]).await;
    let other = plan_fetch(&session, &reads, want, &[base]).await;
    assert_eq!(again, other);
    session.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_clone_of_one_branch_reads_no_closure_of_the_others() {
    const BRANCHES: usize = 400;
    let directory = tempfile::tempdir().unwrap();
    let (base, mut commits) = history(directory.path(), 1_000, BRANCHES, 5 * BRANCHES);
    let tips = commits.split_off(4 * BRANCHES);
    let (mut session, reads) = delete_one_of_many_branches(directory.path(), base, &tips).await;
    // No page of an earlier view is in memory.
    session.view = None;
    let (objects, requests, bytes) = plan_fetch(&session, &reads, tips[1], &[]).await;
    assert_eq!(
        objects,
        missing(directory.path(), [&tips[1]], &[], None).len()
    );
    let view = session.open().await;
    reads.0.lock().unwrap().clear();
    view.git_visibility_index().await.unwrap();
    let complete = std::mem::take(&mut *reads.0.lock().unwrap());
    let complete = complete.iter().map(|(_, bytes)| bytes).sum::<u64>();
    println!("{objects} objects: {requests} requests, {bytes} of {complete} bytes");
    // The branches share pieces of closures, which one request reads. Each closure has a
    // table of its own that names them.
    assert!(requests <= 8 && 3 * bytes < 2 * complete);
    session.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_branch_on_top_of_another_one_reads_no_closure_of_the_rest() {
    const BRANCHES: usize = 400;
    let directory = tempfile::tempdir().unwrap();
    let directory = directory.path();
    let (base, mut commits) = history(directory, 1_000, BRANCHES, 5 * BRANCHES);
    let tips = commits.split_off(4 * BRANCHES);
    let (mut session, reads) = delete_one_of_many_branches(directory, base, &tips).await;
    let view = session.open().await;
    reads.0.lock().unwrap().clear();
    view.git_visibility_index().await.unwrap();
    drop(view);
    let cost = || {
        let read = std::mem::take(&mut *reads.0.lock().unwrap());
        (read.len(), read.iter().map(|(_, bytes)| bytes).sum::<u64>())
    };
    let (_, complete) = cost();

    // Git sends the changed directories as deltas. Only the other branch has their bases.
    let mut costs = Vec::new();
    for (name, parent, file) in [
        ("near", base, "d000/f000000"),
        ("far", tips[BRANCHES / 2], "perf/200/000000"),
    ] {
        // No page of an earlier view is in memory.
        session.view = None;
        let change = format!("M 100644 inline {file}\ndata 4\n{name}\n");
        let create = branch_off(directory, name, parent, &change);
        cost();
        session.push(directory, vec![create]).await;
        costs.push(cost());
    }
    println!("{costs:?} requests and bytes, {complete} bytes in all closures");
    let [near, far] = costs[..] else {
        panic!("two pushes");
    };
    assert!(far.0 <= near.0 + 8 && far.1 <= near.1 + complete / 4);
    session.runtime.shutdown().await;
}

/// Create an annotated tag on a commit or another tag.
fn annotate(directory: &Path, name: &str, kind: &str, target: ObjectId) -> RefUpdate {
    let tag = format!("object {target}\ntype {kind}\ntag {name}\ntagger {PERSON}\n\n\n");
    let tag = git(directory, &["mktag"], tag.as_bytes());
    RefUpdate {
        name: format!("refs/tags/{name}"),
        old: None,
        new: Some(ObjectId::from_hex(tag.trim_ascii_end()).unwrap()),
    }
}

/// Count the objects that the evidence of a push lists.
fn listed_objects(logged: &LoggedPublication) -> usize {
    let capsules = logged.leaf.capsules().iter();
    let listed = capsules.map(|capsule| {
        let evidence = capsule.visibility_delta().unwrap().unwrap();
        let edits = evidence.edits().values();
        edits
            .map(|edit| edit.added.len() + edit.removed.len())
            .sum::<usize>()
    });
    listed.sum()
}

#[tokio::test(flavor = "multi_thread")]
async fn tags_of_one_push_list_their_common_history_only_once() {
    const TAGS: usize = 40;
    for is_mirror in [true, false] {
        let developer = Developer::new(7);
        let directory = developer.directory.path();
        let (_, commits) = history(directory, 200, 1, 2 * TAGS);
        let tags = commits.chunks(2).enumerate().map(|(number, commits)| {
            // The order of their names is not the order of their commits.
            let name = format!("v{:02}", TAGS - number);
            annotate(directory, &name, "commit", commits[0])
        });
        let mut updates = tags.collect::<Vec<_>>();
        updates.sort_by(|left, right| left.name.cmp(&right.name));
        let main = RefUpdate {
            name: MAIN.to_owned(),
            old: None,
            new: commits.last().copied(),
        };
        let reads = Arc::new(Reads::default());
        let store = Store::new(Arc::new(object_store::memory::InMemory::new()))
            .with_storage_observer(reads.clone());
        let mut session = Session::new(store).await;
        // A push that publishes directly has no other ref to build on.
        session.borrows = false;
        if is_mirror {
            updates.push(main);
        } else {
            session.push(directory, vec![main]).await;
            session.checkpoint().await;
        }
        let tips = updates.iter().filter_map(|update| update.new);
        let objects = developer.closure(&tips.collect::<Vec<_>>()).len();
        let refs = updates.len();
        reads.0.lock().unwrap().clear();
        session.push(directory, updates).await;
        let requests = reads.0.lock().unwrap().len();
        let listed = listed_objects(session.waiting.last().unwrap());
        println!("{refs} refs list {listed} of {objects} objects after {requests} requests");
        // Each one also takes the tag away that it builds on.
        assert!(listed < objects + refs);
        assert_view(&session, &developer, "many tags").await;
        session.checkpoint().await;
        assert_view(&session, &developer, "checkpoint").await;
        session.runtime.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_branch_from_an_old_release_lists_only_what_follows_it() {
    const RELEASES: usize = 4;
    const COMMITS: usize = 30;
    let mut developer = Developer::new(7);
    let directory = developer.directory.path().to_owned();
    let (_, commits) = history(&directory, 300, 1, RELEASES * COMMITS);
    let main = RefUpdate {
        name: MAIN.to_owned(),
        old: None,
        new: commits.last().copied(),
    };
    let releases = commits.chunks(COMMITS).enumerate();
    let releases = releases.map(|(number, commits)| {
        // Every second release is a tag of its candidate's tag.
        let name = format!("v{number}");
        let candidate = annotate(&directory, &format!("{name}-rc"), "commit", commits[0]);
        match number % 2 {
            0 => annotate(&directory, &name, "commit", commits[0]),
            _ => annotate(&directory, &name, "tag", candidate.new.unwrap()),
        }
    });
    let everything = std::iter::once(main).chain(releases).collect::<Vec<_>>();
    let releases = [(1, 0, true), (2, 5, true), (2, 0, false)];
    // A new owner does not know what the commits of `main` added.
    let owners = [true, false].into_iter();
    for (has_history, (release, distance, borrows)) in
        owners.flat_map(|has_history| releases.map(|release| (has_history, release)))
    {
        let reads = Arc::new(Reads::default());
        let store = Store::new(Arc::new(object_store::memory::InMemory::new()))
            .with_storage_observer(reads.clone());
        let mut session = Session::new(store).await;
        session.push(&directory, everything.clone()).await;
        session.checkpoint().await;
        session.history = session.history.filter(|_| has_history);
        session.borrows = borrows;
        let fix = developer.commit(vec![commits[release * COMMITS + distance]]);
        let create = RefUpdate {
            name: "refs/heads/fix".to_owned(),
            old: None,
            new: Some(fix),
        };
        reads.0.lock().unwrap().clear();
        session.push(&directory, vec![create]).await;
        let requests = reads.0.lock().unwrap().len();
        let listed = listed_objects(session.waiting.last().unwrap());
        println!(
            "{distance} commits after release {release}: {listed} objects, {requests} requests"
        );
        let commit = commits[release * COMMITS];
        let known = developer.closure([&commit]);
        let mut objects = developer.closure([&fix]);
        if borrows {
            objects.retain(|oid| !known.contains(oid));
        }
        // Evidence that builds on a tag also takes away the tags that the branch lacks.
        let tags = if borrows { 1 + release % 2 } else { 0 };
        assert_eq!(listed, objects.len() + tags);
        // The way back to the release takes a few reads for each commit.
        assert!(requests <= 14 + 3 * distance, "{requests} requests");
        assert_view(&session, &developer, "fix").await;
        session.runtime.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_branch_from_an_old_commit_reads_its_history_in_large_steps() {
    let commits = setting("COMMITS", 1_200);
    let mut developer = Developer::new(7);
    let directory = developer.directory.path().to_owned();
    let (_, commits) = history(&directory, 1_000, 1, commits);
    let reads = Arc::new(Reads::default());
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()))
        .with_storage_observer(reads.clone());
    let mut session = Session::new(store).await;
    let create = |name: &str, new| RefUpdate {
        name: name.to_owned(),
        old: None,
        new: Some(new),
    };
    let main = create(MAIN, *commits.last().unwrap());
    session.push(&directory, vec![main]).await;
    // An owner that ends before the next checkpoint loses its history.
    session.history = None;
    session.checkpoint().await;
    // No release and no earlier push is near.
    let fix = developer.commit(vec![commits[commits.len() / 2]]);
    reads.0.lock().unwrap().clear();
    let started = Instant::now();
    let topic = create("refs/heads/fix", fix);
    session.push(&directory, vec![topic]).await;
    let elapsed = started.elapsed();
    let read = std::mem::take(&mut *reads.0.lock().unwrap());
    let bytes = read.iter().map(|(_, bytes)| bytes).sum::<u64>();
    let listed = listed_objects(session.waiting.last().unwrap());
    let requests = read.len();
    println!("{listed} objects, {requests} requests, {bytes} bytes, {elapsed:?}");
    assert_eq!(listed, developer.closure([&fix]).len());
    // Single reads of all the trees took 85 requests.
    assert!(requests <= 45, "{requests} requests");
    session.runtime.shutdown().await;
}

/// Import a long branch into a repository that is not empty.
async fn import_branch(
    session: &mut Session,
    developer: &mut Developer,
    commits: usize,
) -> Vec<ObjectId> {
    let directory = developer.directory.path().to_owned();
    let start = developer.commit(Vec::new());
    let (_, commits) = history(&directory, 1_000, 1, commits);
    for (name, new) in [
        ("refs/heads/start", start),
        (MAIN, commits[commits.len() - 1]),
    ] {
        session.push(&directory, vec![created(name, new)]).await;
    }
    commits
}

fn created(name: &str, new: ObjectId) -> RefUpdate {
    RefUpdate {
        name: name.to_owned(),
        old: None,
        new: Some(new),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn many_refs_at_old_commits_read_their_history_together() {
    const COMMITS: usize = 1_200;
    const REFS: usize = 100;
    // The owner that took the import knows what each commit added. A new one learns that
    // from the checkpoint, if this recorded it. Each one opens the new checkpoint first,
    // which takes about ten requests.
    for (has_history, is_recorded, most) in
        [(true, true, 14), (false, true, 25), (false, false, 25)]
    {
        let mut developer = Developer::new(7);
        let directory = developer.directory.path().to_owned();
        let reads = Arc::new(Reads::default());
        let store = Store::new(Arc::new(object_store::memory::InMemory::new()))
            .with_storage_observer(reads.clone());
        let mut session = Session::new(store).await;
        let commits = import_branch(&mut session, &mut developer, COMMITS).await;
        if !is_recorded {
            session.history = None;
        }
        session.checkpoint().await;
        if !has_history {
            session.history = None;
        }
        let commits = commits.iter().step_by(COMMITS / REFS).enumerate();
        let updates = commits.map(|(number, commit)| match number % 3 {
            0 => annotate(&directory, &format!("v{number}"), "commit", *commit),
            1 => created(&format!("refs/tags/light-{number}"), *commit),
            _ => created(&format!("refs/heads/old-{number}"), *commit),
        });
        let updates = updates.collect::<Vec<_>>();
        reads.0.lock().unwrap().clear();
        let started = Instant::now();
        session.push(&directory, updates).await;
        let elapsed = started.elapsed();
        let read = std::mem::take(&mut *reads.0.lock().unwrap());
        let bytes = read.iter().map(|(_, bytes)| bytes).sum::<u64>();
        let requests = read.len();
        let listed = listed_objects(session.waiting.last().unwrap());
        println!("{listed} objects, {requests} requests, {bytes} bytes, {elapsed:?}");
        assert!(requests <= most, "{requests} requests");
        assert_view(&session, &developer, "old commits").await;
        session.runtime.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn refs_that_come_back_list_their_common_history_only_once() {
    const COMMITS: usize = 1_200;
    const REFS: usize = 100;
    let mut developer = Developer::new(7);
    let directory = developer.directory.path().to_owned();
    let mut session =
        Session::new(Store::new(Arc::new(object_store::memory::InMemory::new()))).await;
    let commits = import_branch(&mut session, &mut developer, COMMITS).await;
    // Names do not tell which of the refs is older.
    let refs = (0..REFS).map(|number| {
        let commit = commits[number * 37 % REFS * (COMMITS / REFS)];
        match number % 2 {
            0 => annotate(&directory, &format!("v{number}"), "commit", commit),
            _ => created(&format!("refs/heads/old-{number}"), commit),
        }
    });
    let refs = refs.collect::<Vec<_>>();
    session.push(&directory, refs.clone()).await;
    session.checkpoint().await;
    // From now on only the checkpoint knows what they reach. It has one closure for each,
    // and nothing tells how these differ.
    session.history = None;
    let deleted = refs.iter().map(|update| RefUpdate {
        name: update.name.clone(),
        old: update.new,
        new: None,
    });
    session.push(&directory, deleted.collect()).await;
    session.push(&directory, refs).await;
    let listed = listed_objects(session.waiting.last().unwrap());
    let everything = developer.closure([&commits[COMMITS - 1]]).len();
    println!("{listed} objects of {everything}");
    // Each tag also adds itself, and takes away the one before it.
    assert!(listed <= everything + REFS, "{listed} of {everything}");
    assert_view(&session, &developer, "refs that came back").await;
    session.checkpoint().await;
    assert_view(&session, &developer, "checkpoint").await;
    session.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn history_that_is_sent_again_is_neither_listed_nor_stored_again() {
    const COMMITS: usize = 1_200;
    for has_history in [true, false] {
        let mut developer = Developer::new(7);
        let directory = developer.directory.path().to_owned();
        let mut session =
            Session::new(Store::new(Arc::new(object_store::memory::InMemory::new()))).await;
        let commits = import_branch(&mut session, &mut developer, COMMITS).await;
        session.checkpoint().await;
        if !has_history {
            session.history = None;
        }
        session.is_known = false;
        let start = commits[COMMITS - 100];
        let fix = developer.commit(vec![start]);
        let everything = developer.closure([&commits[COMMITS - 1]]);
        for (name, new) in [("fix", fix), ("old", start)] {
            let branch = created(&format!("refs/heads/{name}"), new);
            session.push(&directory, vec![branch]).await;
            let logged = session.waiting.last().unwrap();
            let listed = listed_objects(logged);
            let packs = logged.leaf.capsules().iter();
            let packs = packs.flat_map(|capsule| capsule.git_packs());
            let stored = packs.map(|pack| pack.object_count()).sum::<u64>();
            println!("{name}: {listed} objects listed, {stored} stored");
            let changed = &everything ^ &developer.closure([&new]);
            assert!(listed <= changed.len(), "{listed} of {}", changed.len());
            assert_eq!(stored == 0, new == start, "{stored} objects");
        }
        assert_view(&session, &developer, "sent again").await;
        session.checkpoint().await;
        assert_view(&session, &developer, "checkpoint").await;
        session.runtime.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn refs_at_old_commits_list_only_how_they_differ_from_their_branch() {
    const COMMITS: usize = 1_200;
    /// Whether a checkpoint records the branch, whether its owner still knows what each
    /// commit added, and whether the branch moves on before.
    const CASES: [(bool, bool, bool); 4] = [
        (false, true, false),
        (true, true, false),
        (true, true, true),
        (true, false, true),
    ];
    for (is_recorded, has_history, moves_on) in CASES {
        let mut developer = Developer::new(7);
        let directory = developer.directory.path().to_owned();
        let reads = Arc::new(Reads::default());
        let store = Store::new(Arc::new(object_store::memory::InMemory::new()))
            .with_storage_observer(reads.clone());
        let mut session = Session::new(store).await;
        let commits = import_branch(&mut session, &mut developer, COMMITS).await;
        let mut tip = commits[COMMITS - 1];
        for _ in 0..if moves_on { 3 } else { 0 } {
            let next = RefUpdate {
                old: Some(tip),
                ..created(MAIN, developer.commit(vec![tip]))
            };
            tip = next.new.unwrap();
            session.push(&directory, vec![next]).await;
        }
        if is_recorded {
            session.checkpoint().await;
        }
        assert!(session.history.is_some());
        if !has_history {
            session.history = None;
        }
        let everything = developer.closure([&tip]);
        // The first push after a checkpoint opens it, and follows the chain of deltas
        // that hold the root tree which it changes.
        let mut most = if is_recorded { 30 } else { 0 };
        for behind in [1, 40, 300, 1_100] {
            let start = commits[COMMITS - 1 - behind];
            let fix = developer.commit(vec![start]);
            let branch = created(&format!("refs/heads/fix-{behind}"), fix);
            let tag = annotate(&directory, &format!("v{behind}"), "commit", start);
            for update in [branch, tag] {
                let new = update.new.unwrap();
                reads.0.lock().unwrap().clear();
                session.push(&directory, vec![update]).await;
                let requests = reads.0.lock().unwrap().len();
                let listed = listed_objects(session.waiting.last().unwrap());
                println!("{behind} commits behind: {listed} objects, {requests} requests");
                let changed = &everything ^ &developer.closure([&new]);
                assert!(listed <= changed.len(), "{listed} of {}", changed.len());
                assert!(requests <= most, "{requests} requests");
                most = if is_recorded { 8 } else { 0 };
            }
        }
        assert_view(&session, &developer, "old commits").await;
        session.checkpoint().await;
        assert_view(&session, &developer, "checkpoint").await;
        session.runtime.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_push_keeps_the_history_of_the_default_branch_or_else_of_the_longest() {
    let mut developer = Developer::new(7);
    let directory = developer.directory.path().to_owned();
    let mut session =
        Session::new(Store::new(Arc::new(object_store::memory::InMemory::new()))).await;
    let long = |commits: usize| history(&directory, commits, 1, commits).1;
    let (short, longer, main, longest) = (long(60), long(90), long(50), long(120));
    let pushes = [
        vec![("refs/heads/short", &short), ("refs/heads/longer", &longer)],
        vec![(MAIN, &main)],
        vec![("refs/heads/longest", &longest)],
    ];
    for (pushed, known) in pushes.into_iter().zip([&longer, &main, &main]) {
        let updates = pushed
            .iter()
            .map(|(name, commits)| created(name, commits[commits.len() - 1]));
        session.push(&directory, updates.collect()).await;
        // Nothing else tells an owner about the commits between two pushes.
        let start = known[known.len() / 2];
        let fix = developer.commit(vec![start]);
        let name = format!("refs/heads/fix-{fix}");
        session.push(&directory, vec![created(&name, fix)]).await;
        let listed = listed_objects(session.waiting.last().unwrap());
        let tip = known[known.len() - 1];
        let changed = &developer.closure([&tip]) ^ &developer.closure([&fix]);
        assert!(listed <= changed.len(), "{listed} of {}", changed.len());
    }
    assert_view(&session, &developer, "branches").await;
    session.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_checkpoint_forgets_the_older_tips_of_a_branch_that_was_rewritten() {
    let mut developer = Developer::new(7);
    let directory = developer.directory.path().to_owned();
    let (_, commits) = history(&directory, 100, 1, 200);
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
    let mut session = Session::new(store).await;
    let old = commits.last().copied();
    let rewritten = Some(developer.commit(vec![commits[100]]));
    for (old, new) in [(None, old), (old, rewritten)] {
        let name = MAIN.to_owned();
        let update = RefUpdate { name, old, new };
        session.push(&directory, vec![update]).await;
    }
    assert!(session.history.is_some());
    session.checkpoint().await;
    assert_view(&session, &developer, "checkpoint").await;
    let topic = RefUpdate {
        name: "refs/heads/topic".to_owned(),
        old: None,
        new: Some(developer.commit(vec![commits[50]])),
    };
    session.push(&directory, vec![topic]).await;
    assert_view(&session, &developer, "topic").await;
    session.runtime.shutdown().await;
}

/// Commit `count` versions of a file with that many random bytes. Each version changes
/// one small block of it. Returns every commit with its file.
fn versions(directory: &Path, bytes: u32, count: usize) -> Vec<(ObjectId, ObjectId)> {
    const BLOCK: usize = 32;
    let mut content = (0..bytes / 32)
        .flat_map(|block| *blake3::hash(&block.to_le_bytes()).as_bytes())
        .collect::<Vec<_>>();
    let mut stream = Vec::new();
    for version in 0..count {
        let changed = blake3::hash(format!("push {version}").as_bytes());
        let offset = version * 997 * BLOCK % content.len();
        content[offset..offset + BLOCK].copy_from_slice(changed.as_bytes());
        writeln!(stream, "commit {MAIN}\nmark :{}", version + 1).unwrap();
        writeln!(stream, "committer {PERSON}\ndata 4\npush").unwrap();
        let length = content.len();
        writeln!(stream, "M 100644 inline file\ndata {length}").unwrap();
        stream.extend_from_slice(&content);
        stream.push(b'\n');
    }
    let commits = import(directory, &stream).into_iter();
    let versions = commits.map(|commit| {
        let file = git(directory, &["rev-parse", &format!("{commit}:file")], b"");
        (commit, ObjectId::from_hex(file.trim_ascii_end()).unwrap())
    });
    versions.collect()
}

/// The origin never has the newest pushes when a checkpoint starts. So their deltas build
/// on objects that the merges since then also have as deltas.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_stays_few_deltas_long_while_checkpoints_run_beside_its_pushes() {
    let directory = tempfile::tempdir().unwrap();
    let versions = versions(directory.path(), 64 * 1024, 60);
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
    let mut session = Session::new(store).await;
    let mut old = None;
    for (push, (commit, _)) in versions.iter().enumerate() {
        let name = MAIN.to_owned();
        let new = Some(*commit);
        let update = RefUpdate { name, old, new };
        session.push(directory.path(), vec![update]).await;
        old = new;
        if push % 4 == 3 {
            session.install_first(session.waiting.len() - 2).await;
            session.checkpoint_origin().await;
        }
    }
    let view = session.open().await;
    let repository = session.repository(&view).await;
    let cancel = CancellationToken::new();
    let operation = repository.operation(OperationKind::Content, &cancel);
    let operation = operation.await.unwrap();
    let files = versions.iter().map(|(_, file)| *file).collect::<Vec<_>>();
    let read = operation.read_objects(&files).await;
    let read = operation.finish(read).await.unwrap();
    // `None` stands for more than eight deltas.
    let deltas = read.iter().map(|file| Some(file.chain.as_ref()?.len()));
    let deltas = deltas.collect::<Vec<_>>();
    assert!(deltas.iter().all(Option::is_some), "{deltas:?}");
    session.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_large_file_stays_cheap_to_read_after_many_pushes() {
    const PUSHES: usize = 40;
    // One full copy takes far more bytes than the deltas of many pushes.
    const BYTES: u32 = 1280 * 1024;
    let directory = tempfile::tempdir().unwrap();
    let versions = versions(directory.path(), BYTES, PUSHES);
    let reads = Arc::new(Reads::default());
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()))
        .with_storage_observer(reads.clone());
    let mut session = Session::new(store).await;
    let mut old = None;
    for (push, (commit, _)) in versions.iter().enumerate() {
        let name = MAIN.to_owned();
        let new = Some(*commit);
        let update = RefUpdate { name, old, new };
        session.push(directory.path(), vec![update]).await;
        old = new;
        if push % 9 == 8 {
            session.checkpoint().await;
        }
    }
    session.checkpoint().await;

    let view = session.open().await;
    let runtime = Arc::new(RemoteGitRuntime::default());
    let repository = repository(&session.layout, &runtime, &view).await;
    for (_, file) in [versions[PUSHES - 1], versions[PUSHES / 2], versions[0]] {
        reads.0.lock().unwrap().clear();
        let cancel = CancellationToken::new();
        let operation = repository.operation(OperationKind::Content, &cancel);
        let operation = operation.await.unwrap();
        let read = operation.read_object(file).await;
        operation.finish(read).await.unwrap();
        let read = std::mem::take(&mut *reads.0.lock().unwrap());
        let bytes = read.iter().map(|(_, bytes)| bytes).sum::<u64>();
        println!("{} requests, {bytes} bytes", read.len());
        // One full copy, and few deltas on top of it.
        assert!(read.len() <= 24 && bytes < 2 * u64::from(BYTES));
    }
    runtime.shutdown().await;
    session.runtime.shutdown().await;
}

/// A repository whose browse indexes follow its pushes, as in the server's background.
struct Browsed {
    directory: tempfile::TempDir,
    objects: Arc<CountingObjectStore>,
    session: Session,
    commits: Vec<ObjectId>,
    tip: Option<ObjectId>,
    options: RepositoryOptions,
}

impl Browsed {
    /// Write a history without pushing any of it.
    async fn new(files: usize, commits: usize) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let (_, commits) = history(directory.path(), files, 1, commits);
        let objects = Arc::new(object_store::memory::InMemory::new());
        let objects = Arc::new(CountingObjectStore::new(objects));
        Self {
            directory,
            session: Session::new(Store::new(objects.clone())).await,
            objects,
            commits,
            tip: None,
            options: options(),
        }
    }

    /// Move the default branch to one of the commits, at the origin too.
    async fn push(&mut self, position: usize) {
        let new = Some(self.commits[position]);
        let update = RefUpdate {
            name: MAIN.to_owned(),
            old: self.tip,
            new,
        };
        let directory = self.directory.path();
        self.session.push(directory, vec![update]).await;
        self.session.install().await;
        self.tip = new;
    }

    async fn try_index(
        &self,
        cancel: &CancellationToken,
    ) -> Result<Option<BrowseIndexes>, browse_indexes::Error> {
        // Nothing that an earlier pass read helps this one.
        let runtime = Arc::new(RemoteGitRuntime::default());
        let layout = &self.session.layout;
        let (identity, runs) = (identity(), Arc::clone(&runtime));
        let options = self.options;
        let built = browse_indexes::ensure(layout, &identity, runs, options, LIMIT, None, cancel);
        let built = built.await;
        runtime.shutdown().await;
        built
    }

    async fn index(&self) -> BrowseIndexes {
        let built = self.try_index(&CancellationToken::new()).await;
        built.unwrap().unwrap()
    }

    /// Read a complete index whole, which finds any damage in it.
    async fn load(
        &self,
        indexes: &BrowseIndexes,
    ) -> Result<(SplitCommitGraph, PathStateIndex), crab_metadata::error::MetadataError> {
        let layout = &self.session.layout;
        let store = layout.store();
        let hash = indexes.commit_graph_hash();
        let graph = load_split_commit_graph(store, layout, hash, LIMIT).await?;
        let hash = indexes.path_state_hash().unwrap();
        let paths = load_path_state(store, layout, hash, &graph, LIMIT).await?;
        Ok((graph, paths))
    }

    /// Compare the last change of every path in a complete index with what Git tells.
    async fn assert_attribution(&self, indexes: &BrowseIndexes) -> PathStateIndex {
        let (graph, paths) = self.load(indexes).await.unwrap();
        let tip = self.tip.unwrap();
        let revision = tip.to_string();
        let args = ["log", "--first-parent", "--no-renames", "--name-only"];
        let args = [&args[..], &["--format=:%H", &revision]].concat();
        let log = String::from_utf8(git(self.directory.path(), &args, b"")).unwrap();
        let mut latest = BTreeMap::new();
        let mut commit = "";
        for line in log.lines().filter(|line| !line.is_empty()) {
            if let Some(oid) = line.strip_prefix(':') {
                commit = oid;
                continue;
            }
            // A change of a file is one of its directories too.
            let ends = line.match_indices('/').map(|(end, _)| end);
            for end in ends.chain([line.len()]) {
                latest.entry(&line[..end]).or_insert(commit);
            }
        }
        let names = latest.keys().map(|path| path.as_bytes());
        let names = names.collect::<Vec<_>>();
        let start = tip.as_bytes().try_into().unwrap();
        let found = paths.latest(&graph, start, &names).unwrap();
        let found = found.iter().map(|commit| ObjectId::from(commit.oid));
        let found = found.map(|commit| commit.to_string()).collect::<Vec<_>>();
        assert_eq!(found, latest.into_values().collect::<Vec<_>>());
        paths
    }

    /// Overwrite stored layers of an index with other bytes, or with too few.
    async fn damage(&self, paths: &PathStateIndex, layers: std::ops::RangeTo<usize>, is_cut: bool) {
        let layout = &self.session.layout;
        for layer in &paths.descriptor().layers[layers] {
            let path = layout.repo_path(&layer.path);
            let length = if is_cut { layer.bytes / 2 } else { layer.bytes };
            let bytes = bytes::Bytes::from(vec![0; length as usize]);
            layout.store().put_overwrite(&path, bytes).await.unwrap();
        }
    }

    async fn published_records(&self) -> usize {
        let records = load_retained_browse_indexes(&self.session.layout).await;
        records.unwrap().len()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_index_pass_after_a_small_push_reads_little_of_what_is_stored() {
    // The last of these layers is long, because a pass reads a short one whole.
    let mut browsed = Browsed::new(20_000, 1_056).await;
    browsed.push(1_054).await;
    browsed.session.checkpoint().await;
    let first = browsed.index().await;
    let paths = browsed.assert_attribution(&first).await;
    let layers = &paths.descriptor().layers;
    let stored: u64 = layers.iter().map(|layer| layer.bytes).sum();
    let layout = browsed.session.layout.clone();
    let layers = layers.iter().map(|layer| layout.repo_path(&layer.path));
    let layers = layers.collect::<Vec<_>>();
    browsed.push(1_055).await;
    let records = browsed.published_records().await;
    let directory = layout.repo_path("metadata/path-state/layers");
    browsed.objects.meter_prefix(directory);
    browsed.objects.reset();
    let next = browsed.index().await;
    let (requests, puts) = (browsed.objects.requests(), browsed.objects.put_requests());
    let bytes = browsed.objects.metered_response_bytes();
    let total = browsed.objects.response_bytes();
    println!(
        "{} reads of {total} bytes and {puts} writes; {bytes} of {stored} bytes of path state",
        requests.len(),
    );
    for request in &requests {
        println!("{:?} {}", request.kind, request.location);
    }
    let is_stored = |location: &str| layers.iter().any(|path| path.as_ref() == location);
    let whole = requests.iter().filter(|request| {
        request.kind == ObjectReadKind::Full && is_stored(request.location.as_ref())
    });
    assert_eq!(whole.count(), 0);
    assert!(bytes * 10 < stored, "{bytes} of {stored} bytes");
    // No reader needs a record without path state shortly before the complete one.
    assert_eq!(browsed.published_records().await, records + 1);
    browsed.assert_attribution(&next).await;
    browsed.session.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_index_pass_that_meets_damage_builds_its_index_anew() {
    for is_cut in [false, true] {
        let mut browsed = Browsed::new(4, 42).await;
        browsed.push(40).await;
        let first = browsed.index().await;
        let paths = browsed.assert_attribution(&first).await;
        let all = ..paths.descriptor().layers.len();
        browsed.damage(&paths, all, is_cut).await;
        browsed.push(41).await;
        let next = browsed.index().await;
        browsed.assert_attribution(&next).await;
        browsed.session.runtime.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_index_pass_without_a_push_repairs_damage_that_no_push_met() {
    // The second push adds a commit, or removes all but a few.
    for moved in [41, 5] {
        let mut browsed = Browsed::new(4, 42).await;
        browsed.push(40).await;
        let first = browsed.index().await;
        let paths = browsed.assert_attribution(&first).await;
        browsed.damage(&paths, ..1, false).await;
        browsed.push(moved).await;
        // The last layer holds all that this push builds on.
        let next = browsed.index().await;
        assert!(browsed.load(&next).await.is_err());
        let repaired = browsed.index().await;
        browsed.assert_attribution(&repaired).await;
        browsed.session.runtime.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_push_during_the_first_index_build_continues_what_it_stored() {
    let mut browsed = Browsed::new(4, 42).await;
    browsed.push(40).await;
    // This build ends after its first checkpoint, as when the server stops.
    let stopped = CancellationToken::new();
    let checkpoints = browsed.session.layout.repo_path("metadata/path-state/work");
    browsed
        .objects
        .cancel_after_put(checkpoints, stopped.clone());
    assert!(browsed.try_index(&stopped).await.is_err());
    assert_eq!(browsed.published_records().await, 1);
    browsed.push(41).await;
    let indexes = browsed.index().await;
    browsed.assert_attribution(&indexes).await;
    // A build from the start would have published its graph first.
    assert_eq!(browsed.published_records().await, 2);
    browsed.session.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_index_pass_that_outgrows_path_state_publishes_the_other_indexes() {
    let mut browsed = Browsed::new(4, 42).await;
    browsed.push(40).await;
    let first = browsed.index().await;
    let paths = browsed.assert_attribution(&first).await;
    // The stored index still fits with a descriptor for the next graph, but one
    // more layer does not.
    let layers = serde_json::to_value(&paths.descriptor().layers).unwrap();
    let decoded = |layer: &serde_json::Value| {
        let size = layer.get("decoded_bytes").unwrap_or(&layer["bytes"]);
        size.as_u64().unwrap()
    };
    let layers = layers.as_array().unwrap().iter().map(decoded).sum::<u64>();
    let descriptor = serde_json::to_vec(paths.descriptor()).unwrap().len() as u64;
    let limits = ObjectLimits {
        max_path_state_bytes: layers + descriptor + 64,
        ..browsed.options.object_limits()
    };
    let operations = browsed.options.operation_limits();
    browsed.options = RepositoryOptions::new(limits, operations).unwrap();
    browsed.push(41).await;
    let built = browsed.try_index(&CancellationToken::new()).await;
    let layout = &browsed.session.layout;
    let record = crab_metadata::capsule_protocol::load_browse_indexes(layout).await;
    let record = record.unwrap().unwrap();
    assert_ne!(record.state_digest(), first.state_digest());
    assert_eq!((built.is_err(), record.path_state_hash()), (true, None));
    browsed.session.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_commit_graph_that_readers_would_refuse_is_never_uploaded() {
    let mut browsed = Browsed::new(4, 42).await;
    browsed.push(40).await;
    let limits = ObjectLimits {
        max_commit_graph_bytes: 1_024,
        ..browsed.options.object_limits()
    };
    let operations = browsed.options.operation_limits();
    browsed.options = RepositoryOptions::new(limits, operations).unwrap();
    assert!(browsed.try_index(&CancellationToken::new()).await.is_err());
    let layout = &browsed.session.layout;
    let layers = layout.repo_path("metadata/commit-graph");
    let stored = layout.store().list_prefix(&layers).await.unwrap();
    assert!(stored.is_empty());
    browsed.session.runtime.shutdown().await;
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
        // The log's worker does this beside the pushes.
        if push % 64 == 63 {
            session.install().await;
        }
    }
    println!("{files} files, {branches} branches, last 50 of {pushes} pushes");
    session.times.report(50);
    session.install().await;
    let started = Instant::now();
    maintain(&session.layout, None).await;
    println!("one checkpoint of all pushes: {:.1?}", started.elapsed());
    session.rebase().await;
    assert_origin(&session, "checkpoint").await;
    session.runtime.shutdown().await;
}
