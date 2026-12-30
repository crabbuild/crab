//! Count what views of one file's history read at the origin, with local copies.
#![cfg(feature = "publication")]

use std::{
    collections::BTreeMap,
    io::Write as _,
    path::Path,
    process::{Command, Stdio},
    sync::Arc,
    time::Duration,
};

use bytes::Bytes;
use crab_metadata::{
    capsule_protocol::{
        Capsule, CapsuleGitPack, CapsuleRefEdit, CapsuleSection, CapsuleSectionKind,
        CapsuleTransaction, CapsuleVisibilityDelta, load_browse_indexes,
    },
    git_visibility::GitVisibilityEdit,
};
use crab_read::capsule_protocol::{CapsuleReadLimits, CapsuleRepositoryCapture};
use crab_remote::{
    browse_indexes,
    checkpoint::{Publisher, maintain_capsule_repository_observed},
};
use crab_remote_git::{
    Error, GitPath, HistoryTraversal, NoopMetrics, ObjectLimits, OperationContext, OperationKind,
    OperationLimits, PageCursor, PageRequest, RemoteGitRepository, RemoteGitRuntime,
    RemoteGitSnapshot, RepositoryIdentity, RepositoryOptions, Result, Revision, RuntimeOptions,
};
use crab_storage::{LocalBlocks, Store, StoreLayout, test_support::CountingObjectStore};
use futures_util::TryStreamExt as _;
use gix_hash::ObjectId;
use object_store::{
    ObjectStore as _, ObjectStoreExt as _,
    memory::InMemory,
    throttle::{ThrottleConfig, ThrottledStore},
};
use tokio::time::{Instant, sleep};
use tokio_util::sync::CancellationToken;

const MAIN: &str = "refs/heads/main";
const FILE: &str = "src/deep/down/file";
const OTHERS: &str = "others";
const LINES: usize = 400;
const LIMIT: u64 = 1024 * 1024 * 1024;
const LIMITS: CapsuleReadLimits = CapsuleReadLimits {
    max_capsule_bytes: LIMIT,
    max_frontier_bytes: LIMIT,
};
/// The time until the origin answers. The clock moves only while everything waits for it.
const DISTANCE: Duration = Duration::from_millis(100);
/// Room for all indexes, and for what a view reads of the pack. The whole pack of a long
/// history takes more than the quarter that one load may have.
const SMALL_DISK: u64 = 16 * 1024 * 1024;
const LARGE_DISK: u64 = 64 * 1024 * 1024;

struct History {
    /// How often one line of [`FILE`] changes.
    changes: usize,
    /// The change that replaces all lines instead.
    rewrite: Option<usize>,
    /// Files in another directory. One of them changes after each change of [`FILE`].
    others: usize,
    /// How many objects Git tries as the base of a delta.
    window: usize,
}

/// Without deltas, another directory keeps the versions of a file far apart in the pack.
const LONG: History = History {
    changes: 100,
    rewrite: None,
    others: 1500,
    window: 0,
};
const SHORT: History = History {
    changes: 24,
    rewrite: None,
    others: 0,
    window: 10,
};
/// The view of one file needs few of the pages and objects.
const WIDE: History = History {
    changes: 2,
    rewrite: None,
    others: 15_000,
    window: 10,
};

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
    child.stdin.take().unwrap().write_all(input).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "git {args:?}");
    output.stdout
}

/// A line that has nothing in common with those of other numbers.
fn line(number: usize) -> String {
    blake3::hash(&number.to_le_bytes()).to_hex().to_string()
}

/// Commits for `git fast-import`.
#[derive(Default)]
struct Commits {
    stream: Vec<u8>,
    count: usize,
}

impl Commits {
    /// Begin the next commit of a branch, which can name its parents.
    fn begin(&mut self, branch: &str, parents: &str) {
        self.count += 1;
        let (mark, seconds) = (self.count, 1_700_000_000 + self.count);
        let person = format!("Test <test@example.invalid> {seconds} +0000");
        let head = format!("commit {branch}\nmark :{mark}\ncommitter {person}\ndata 4\nnext");
        write!(self.stream, "{head}\n{parents}").unwrap();
    }

    fn add(&mut self, path: &str, content: &str) {
        let size = content.len();
        let head = format!("M 100644 inline {path}\ndata {size}");
        writeln!(self.stream, "{head}\n{content}").unwrap();
    }
}

impl History {
    fn commits(&self) -> Commits {
        let mut lines = (0..LINES).map(line).collect::<Vec<_>>();
        let mut commits = Commits::default();
        for commit in 0..2 * self.changes {
            commits.begin(MAIN, "");
            let other = |number: usize| format!("{OTHERS}/{number}");
            if commit == 0 {
                for number in 0..self.others {
                    commits.add(&other(number), &line(number));
                }
            }
            if commit % 2 == 1 {
                commits.add(&other(commit), "changed");
                continue;
            }
            if self.rewrite == Some(commit / 2) {
                let number = |number| line(LINES * commit + number);
                lines = (0..LINES).map(number).collect();
            }
            lines[commit * 7 % LINES] = line(LINES + commit);
            commits.add(FILE, &lines.join("\n"));
        }
        commits
    }
}

/// Files that vanish, come back, become directories, and get changes from merges.
fn shapes() -> Commits {
    const SIDE: &str = "refs/heads/side";
    const FIRST: &str = "one\ntwo\nthree\n";
    const SECOND: &str = "one\n2\nthree\n";
    const THIRD: &str = "one\n2\nthree\nfour\n";
    type Changes = &'static [(&'static str, Option<&'static str>)];
    let history: [(&str, &str, Changes); 14] = [
        (MAIN, "", &[("a/file", Some(FIRST)), ("b", Some(FIRST))]),
        (MAIN, "", &[("a/file", Some(SECOND))]),
        (MAIN, "", &[("a/file", None)]),
        (MAIN, "", &[("a/file", Some(SECOND))]),
        (SIDE, "from :4\n", &[("a/file", Some(THIRD))]),
        (MAIN, "", &[("b", Some(SECOND))]),
        // What a merge brings counts as its own change.
        (MAIN, "merge :5\n", &[("a/file", Some(THIRD))]),
        (SIDE, "", &[("b", Some(THIRD))]),
        (MAIN, "merge :8\n", &[]),
        (MAIN, "", &[("a", Some(FIRST))]),
        (MAIN, "", &[("a/file", Some(THIRD))]),
        (MAIN, "", &[("a/file/deep", Some(FIRST))]),
        (MAIN, "", &[("a/file", Some(FIRST))]),
        (MAIN, "", &[("a/file", Some(THIRD))]),
    ];
    let mut commits = Commits::default();
    for (branch, parents, changes) in history {
        commits.begin(branch, parents);
        for (path, content) in changes {
            match content {
                Some(content) => commits.add(path, content),
                None => writeln!(commits.stream, "D {path}").unwrap(),
            }
        }
    }
    commits
}

/// Large versions of [`FILE`] that share a line, and then one that has only `rest`.
fn shrunk(versions: usize, rest: &str) -> Commits {
    let mut commits = Commits::default();
    for version in 0..versions {
        let start = 1024 * version;
        let own = (start..start + 1024).map(line).collect::<String>();
        commits.begin(MAIN, "");
        commits.add(FILE, &format!("{own}\nshared"));
    }
    commits.begin(MAIN, "");
    commits.add(FILE, rest);
    commits
}

fn import(directory: &Path, commits: &Commits, window: usize) -> ObjectId {
    git(directory, &["init", "--bare", "--quiet", "."], b"");
    git(directory, &["fast-import", "--quiet"], &commits.stream);
    let window = format!("--window={window}");
    git(directory, &["repack", "-adfq", &window], b"");
    let tip = git(directory, &["rev-parse", MAIN], b"");
    ObjectId::from_hex(tip.trim_ascii_end()).unwrap()
}

/// Read the one pack of a repository, and which objects it has.
fn pack(directory: &Path) -> (CapsuleGitPack, Vec<ObjectId>) {
    let files = std::fs::read_dir(directory.join("objects/pack")).unwrap();
    let mut files = files.map(|file| file.unwrap().path());
    let source = files.find(|path| path.extension().is_some_and(|end| end == "pack"));
    let source = source.unwrap();
    let body = std::fs::read(&source).unwrap();
    let digest = blake3::hash(&body).to_hex();
    let target = directory.join("installed");
    let installed =
        crab_git::pack::install_pack_file_from_path(&target, &source, digest.as_ref(), LIMIT);
    let installed = installed.unwrap();
    let (index, reverse) = (&installed.idx_path, &installed.rev_path);
    let length = body.len() as u64;
    let locations = crab_git::pack_locator::PackLocationIter::open(index, reverse, length);
    let objects = locations.unwrap().map(|location| location.unwrap().oid);
    let objects = objects.collect::<Vec<_>>();
    let kinds = crab_git::pack::object_kinds_from_git_dir(directory, &objects).unwrap();
    let kinds = objects.iter().map(|oid| kinds[oid]).collect::<Vec<_>>();
    let checksum = ObjectId::from_hex(installed.git_sha1.as_bytes()).unwrap();
    let kinds = crab_git::pack_locator::encode_pack_kind_metadata(checksum, &kinds).unwrap();
    let pack = CapsuleGitPack::new(
        Bytes::from(body),
        Bytes::from(std::fs::read(index).unwrap()),
        Bytes::from(std::fs::read(reverse).unwrap()),
        Bytes::from(kinds),
        installed.git_sha1,
        objects.len() as u64,
    );
    (pack.unwrap(), objects)
}

/// The objects of a repository, far away from its servers.
struct Origin {
    directory: tempfile::TempDir,
    bucket: Arc<CountingObjectStore>,
    tip: ObjectId,
}

/// A process with a disk of its own.
struct Server {
    bucket: Arc<CountingObjectStore>,
    layout: StoreLayout<Store>,
    runtime: Arc<RemoteGitRuntime>,
}

/// What a view asked the origin for, and how many of its requests followed one another.
#[derive(Debug)]
struct Reads {
    objects: Vec<String>,
    rounds: u128,
}

/// The commits of one page, and where the next one begins.
type HistoryPage = (Vec<String>, Option<PageCursor>);

impl Reads {
    /// Parts of an index. The small files that name them don't count.
    fn index(&self) -> Vec<&String> {
        let is_part =
            |object: &&String| !object.contains("/manifests/") && !object.contains("/capsules/");
        self.objects.iter().filter(is_part).collect()
    }

    fn packs(&self) -> Vec<&String> {
        let is_pack = |object: &&String| object.contains("/capsules/");
        self.objects.iter().filter(is_pack).collect()
    }
}

impl Origin {
    /// Publish a history and its indexes from one server.
    async fn new(history: History) -> (Self, Server) {
        Self::with(&history.commits(), history.window).await
    }

    async fn with(commits: &Commits, window: usize) -> (Self, Server) {
        let directory = tempfile::tempdir().unwrap();
        let tip = import(directory.path(), commits, window);
        let config = ThrottleConfig {
            wait_get_per_call: DISTANCE,
            wait_list_per_call: DISTANCE,
            ..ThrottleConfig::default()
        };
        let bucket = ThrottledStore::new(InMemory::new(), config);
        let origin = Self {
            bucket: Arc::new(CountingObjectStore::new(Arc::new(bucket))),
            directory,
            tip,
        };
        let writer = origin.server(LARGE_DISK);
        writer.publish(&origin).await;
        (origin, writer)
    }

    /// Start a server with an empty disk.
    fn server(&self, disk: u64) -> Server {
        let blocks = LocalBlocks::new(tempfile::tempfile().unwrap(), disk);
        let store = Store::new(self.bucket.clone())
            .with_target_identity([7; 32])
            .with_local_blocks(blocks);
        Server {
            bucket: Arc::clone(&self.bucket),
            layout: StoreLayout::new(store, "repositories/file-history".to_owned()),
            runtime: Arc::new(RemoteGitRuntime::default()),
        }
    }

    /// Start a server that keeps nothing in memory, so it reads nothing ahead either.
    fn server_without_cache(&self) -> Server {
        let options = RuntimeOptions {
            max_object_cache_entries: 0,
            max_object_cache_bytes: 0,
            max_parsed_cache_entries: 0,
            max_parsed_cache_bytes: 0,
            max_blame_cache_entries: 0,
            max_blame_cache_bytes: 0,
            ..RuntimeOptions::default()
        };
        let runtime = RemoteGitRuntime::new(options, Arc::new(NoopMetrics));
        Server {
            runtime: Arc::new(runtime.unwrap()),
            ..self.server(SMALL_DISK)
        }
    }

    fn git(&self, args: &[&str]) -> Vec<String> {
        let output = git(self.directory.path(), args, b"");
        let output = String::from_utf8(output).unwrap();
        output.lines().map(str::to_owned).collect()
    }

    /// The last commit of every line, as Git tells it when it follows no renames.
    fn blame(&self, path: &str) -> Vec<String> {
        let blame = ["blame", "--first-parent", "--no-follow", "-ls", "--root"];
        let lines = self.git(&[&blame[..], &[MAIN, "--", path]].concat());
        lines.iter().map(|line| line[..40].to_owned()).collect()
    }

    /// The commits that changed a path, as Git tells them.
    fn changes(&self, path: &str) -> Vec<String> {
        let log = ["log", "--first-parent", "--no-renames", "--format=%H"];
        self.git(&[&log[..], &[MAIN, "--", path]].concat())
    }

    fn resolve(&self, revision: &str) -> ObjectId {
        let oid = self.git(&["rev-parse", revision]);
        ObjectId::from_hex(oid[0].as_bytes()).unwrap()
    }

    /// Change a byte of a Git object everywhere in the bucket.
    async fn damage(&self, oid: ObjectId) {
        let files = std::fs::read_dir(self.directory.path().join("objects/pack")).unwrap();
        let mut files = files.map(|file| file.unwrap().path());
        let pack = files.find(|path| path.extension().is_some_and(|end| end == "pack"));
        let pack = pack.unwrap();
        // Each row names an object, its kind and size, and the length and place of its entry.
        let rows = self.git(&["verify-pack", "-v", pack.to_str().unwrap()]);
        let row = rows.iter().find(|row| row.starts_with(&oid.to_string()));
        let mut row = row.unwrap().split_ascii_whitespace().skip(3);
        let mut number = || row.next().unwrap().parse::<usize>().unwrap();
        let (length, start) = (number(), number());
        let entry = &std::fs::read(&pack).unwrap()[start..start + length];
        let mut damaged = 0;
        for object in self
            .bucket
            .list(None)
            .try_collect::<Vec<_>>()
            .await
            .unwrap()
        {
            let body = self.bucket.get(&object.location).await.unwrap();
            let mut body = body.bytes().await.unwrap().to_vec();
            let Some(place) = body.windows(length).position(|bytes| bytes == entry) else {
                continue;
            };
            body[place + length / 2] ^= 1;
            self.bucket
                .put(&object.location, body.into())
                .await
                .unwrap();
            damaged += 1;
        }
        assert!(damaged > 0);
    }
}

impl Server {
    async fn publish(&self, origin: &Origin) {
        let layout = &self.layout;
        let id = "1".repeat(64);
        let root = crab_write::capsule_protocol::initialize(layout, &id, MAIN);
        let root = root.await.unwrap();
        let (pack, objects) = pack(origin.directory.path());
        let tip = origin.tip.to_string();
        let edit = CapsuleRefEdit::new(MAIN, None, Some(tip.clone()), None);
        let transaction = CapsuleTransaction::new(root.record().digest(), vec![edit]).unwrap();
        let objects = objects.iter().map(ToString::to_string).collect();
        let evidence = GitVisibilityEdit::from_replacement_objects(None, tip, objects);
        let evidence = BTreeMap::from([(MAIN.to_owned(), evidence)]);
        let evidence = CapsuleVisibilityDelta::new(evidence).unwrap();
        let section = CapsuleSection::new(
            CapsuleSectionKind::VisibilityDelta,
            evidence.encode().unwrap(),
        );
        let capsule = Capsule::build(&transaction, vec![pack], vec![section]).unwrap();
        let published = crab_write::capsule_protocol::publish(layout, root, &transaction, capsule);
        published.await.unwrap();
        let cancel = CancellationToken::new();
        let publisher = Publisher {
            answers_reads: true,
            ..Publisher::default()
        };
        let checkpoint =
            maintain_capsule_repository_observed(layout, 1, u64::MAX, LIMIT, &cancel, publisher);
        checkpoint.await.unwrap();
        let runtime = Arc::clone(&self.runtime);
        let (identity, options) = (identity(), options());
        let built =
            browse_indexes::ensure(layout, &identity, runtime, options, LIMIT, None, &cancel);
        assert!(built.await.unwrap().unwrap().path_state_hash().is_some());
    }

    /// Lose all memory, but keep what is on the disk.
    async fn restart(&mut self) {
        self.runtime.shutdown().await;
        self.runtime = Arc::new(RemoteGitRuntime::default());
    }

    async fn open(&self) -> RemoteGitRepository {
        let layout = &self.layout;
        let refs = CapsuleRepositoryCapture::current(layout.clone(), None, None);
        let indexes = load_browse_indexes(layout).await.unwrap();
        let view = refs.await.unwrap().git_view(LIMITS).await.unwrap();
        let view = view.with_browse_indexes(indexes);
        let cancel = CancellationToken::new();
        let repository = view.git_repository_from_store(
            layout.clone(),
            identity(),
            Arc::clone(&self.runtime),
            options(),
            LIMIT,
            &cancel,
            None,
        );
        repository.await.unwrap()
    }

    /// Answer one request, and count what it reads once its view is open.
    async fn read<T>(
        &self,
        kind: OperationKind,
        revision: Revision,
        work: impl AsyncFnOnce(&RemoteGitSnapshot, &OperationContext) -> Result<T>,
    ) -> (Result<T>, Reads) {
        let repository = self.open().await;
        // What an earlier request left to the background ends long before this does.
        sleep(600 * DISTANCE).await;
        let cancel = CancellationToken::new();
        let operation = repository.operation(kind, &cancel).await.unwrap();
        let snapshot = repository.snapshot(&revision, &operation).await.unwrap();
        self.bucket.reset();
        let started = Instant::now();
        let answer = work(&snapshot, &operation).await;
        let rounds = started.elapsed().as_millis() / DISTANCE.as_millis();
        let requests = self.bucket.requests().into_iter();
        let objects = requests.map(|request| request.location).collect();
        let answer = operation.finish(answer).await;
        (answer, Reads { objects, rounds })
    }

    /// Name the last commit of every line.
    async fn blame(&self, revision: Revision, path: &'static str) -> (Result<Vec<String>>, Reads) {
        let path = GitPath::new(path).unwrap();
        let blame = async |snapshot: &RemoteGitSnapshot, operation: &OperationContext| {
            let blame = snapshot.blame(&path, operation).await?;
            let lines = blame.ranges.iter().flat_map(|range| {
                let commit = range.commit.oid.to_string();
                std::iter::repeat_n(commit, range.lines as usize)
            });
            Ok(lines.collect::<Vec<_>>())
        };
        self.read(OperationKind::Blame, revision, blame).await
    }

    /// Name the commits that changed a path.
    async fn changes(
        &self,
        path: &'static str,
        limit: usize,
        after: Option<PageCursor>,
    ) -> (Result<HistoryPage>, Reads) {
        let path = GitPath::new(path).unwrap();
        let page = async |snapshot: &RemoteGitSnapshot, operation: &OperationContext| {
            let page = PageRequest::new(limit, after)?;
            let traversal = HistoryTraversal::FirstParent;
            let page = snapshot.path_history(&path, traversal, &page, operation);
            let page = page.await?;
            let commits = page.items.iter().map(|entry| entry.commit.oid.to_string());
            Ok((commits.collect(), page.next))
        };
        self.read(OperationKind::PathHistory, main(), page).await
    }

    /// Name the last commit of everything in a directory.
    async fn last_commits(&self, directory: &'static str) -> (Result<Vec<String>>, Reads) {
        let path = GitPath::new(directory).unwrap();
        let kind = OperationKind::DirectoryAttribution;
        let commits = async |snapshot: &RemoteGitSnapshot, operation: &OperationContext| {
            let page = PageRequest::new(100, None)?;
            let page = snapshot.list_directory(&path, &page, operation).await?;
            let commits = snapshot.latest_directory_entry_commits(&path, &page.items, operation);
            let commits = commits.await?.into_iter();
            Ok(commits.map(|commit| commit.oid.to_string()).collect())
        };
        self.read(kind, main(), commits).await
    }

    /// Whether a view of [`FILE`] stays within `limits`. It finds nothing in memory.
    async fn fits(&mut self, view: OperationKind, limits: OperationLimits) -> bool {
        self.restart().await;
        self.fits_now(view, limits).await
    }

    /// The smallest limit that a view stays within, which is up to 256 of these steps.
    async fn smallest(&self, view: OperationKind, limit: Limit, step: u64) -> u64 {
        let (mut refused, mut fitting) = (0, 256);
        assert!(self.fits_now(view, within(limit, fitting * step)).await);
        while fitting - refused > 1 {
            let middle = u64::midpoint(refused, fitting);
            if self.fits_now(view, within(limit, middle * step)).await {
                fitting = middle;
            } else {
                refused = middle;
            }
        }
        fitting * step
    }

    async fn fits_now(&self, view: OperationKind, limits: OperationLimits) -> bool {
        let repository = self.open().await;
        let cancel = CancellationToken::new();
        let operation = repository.operation_with_limits(view, &cancel, limits);
        let operation = operation.await.unwrap();
        let answer = async {
            let snapshot = repository.snapshot(&main(), &operation).await?;
            let path = GitPath::new(FILE)?;
            if view == OperationKind::Blame {
                return snapshot.blame(&path, &operation).await.map(drop);
            }
            let (page, traversal) = (PageRequest::new(8, None)?, HistoryTraversal::FirstParent);
            let page = snapshot.path_history(&path, traversal, &page, &operation);
            page.await.map(drop)
        };
        let answer = answer.await;
        match operation.finish(answer).await {
            Ok(()) => true,
            Err(Error::LimitExceeded { .. }) => false,
            Err(error) => panic!("{error}"),
        }
    }
}

/// One of the limits of an operation.
type Limit = fn(&mut OperationLimits) -> &mut u64;

fn within(limit: Limit, maximum: u64) -> OperationLimits {
    let mut limits = OperationLimits::default();
    *limit(&mut limits) = maximum;
    limits
}

fn main() -> Revision {
    Revision::Reference(MAIN.to_owned())
}

fn identity() -> RepositoryIdentity {
    RepositoryIdentity::new("memory", "file-history", 1).unwrap()
}

fn options() -> RepositoryOptions {
    RepositoryOptions::new(ObjectLimits::default(), OperationLimits::default()).unwrap()
}

/// Whether the stored bytes of this object failed their check.
fn is_damaged(error: &Error, object: ObjectId) -> bool {
    match error {
        Error::PackedEntryCrcMismatch { oid } => *oid == object,
        // Callers that wait for the same read can also share its error.
        Error::SharedRead { source } => is_damaged(source, object),
        _ => false,
    }
}

#[tokio::test(start_paused = true)]
async fn a_first_blame_reads_many_versions_at_once() {
    let (origin, _) = Origin::new(LONG).await;
    let (lines, reads) = origin.server(SMALL_DISK).blame(main(), FILE).await;
    assert_eq!(lines.unwrap(), origin.blame(FILE));
    assert!(reads.objects.len() <= 10 && reads.rounds <= 7, "{reads:#?}");
}

#[tokio::test(start_paused = true)]
async fn a_history_page_reads_many_versions_at_once() {
    let (origin, _) = Origin::new(LONG).await;
    let (page, reads) = origin.server(SMALL_DISK).changes(FILE, 80, None).await;
    assert_eq!(page.unwrap().0, origin.changes(FILE)[..80]);
    assert!(reads.objects.len() <= 10 && reads.rounds <= 7, "{reads:#?}");
}

/// Longer pages look changes up before they know that they show them.
#[tokio::test(start_paused = true)]
async fn history_pages_of_any_length_name_the_same_commits_as_git() {
    let (origin, _) = Origin::with(&shapes(), 10).await;
    for limit in [1, 2, 3, 20] {
        let server = origin.server(SMALL_DISK);
        for path in ["a/file", "a", "b", "a/file/deep", "never"] {
            let (mut commits, mut after) = (Vec::new(), None);
            loop {
                let (page, next) = server.changes(path, limit, after).await.0.unwrap();
                commits.extend(page);
                after = next;
                if after.is_none() {
                    break;
                }
            }
            assert_eq!(commits, origin.changes(path), "{path} in pages of {limit}");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_blame_of_a_file_that_came_back_is_the_one_of_git() {
    let (origin, _) = Origin::with(&shapes(), 10).await;
    let server = origin.server(SMALL_DISK);
    for path in ["a/file", "b"] {
        let (lines, _) = server.blame(main(), path).await;
        assert_eq!(lines.unwrap(), origin.blame(path), "{path}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_later_blame_finds_all_versions_on_the_disk() {
    let (origin, _) = Origin::new(LONG).await;
    let mut server = origin.server(SMALL_DISK);
    let (first, _) = server.blame(main(), FILE).await;
    server.restart().await;
    let (later, reads) = server.blame(main(), FILE).await;
    assert_eq!(later.unwrap(), first.unwrap());
    assert_eq!((reads.index(), reads.packs()), Default::default());
}

#[tokio::test(start_paused = true)]
async fn a_first_view_brings_the_rest_of_a_small_repository() {
    let (origin, _) = Origin::new(WIDE).await;
    let mut server = origin.server(LARGE_DISK);
    server.blame(main(), FILE).await.0.unwrap();
    server.restart().await;
    let (commits, attribution) = server.last_commits(OTHERS).await;
    let (lines, blame) = server.blame(main(), "others/14999").await;
    assert_eq!((commits.unwrap().len(), lines.unwrap().len()), (100, 1));
    let read = [attribution, blame].map(|reads| reads.index().len() + reads.packs().len());
    assert_eq!(read, [0, 0]);
}

#[tokio::test(start_paused = true)]
async fn a_server_keeps_the_index_that_it_wrote() {
    let (_origin, mut writer) = Origin::new(SHORT).await;
    writer.restart().await;
    let (commits, reads) = writer.last_commits(OTHERS).await;
    assert_eq!(commits.unwrap().len(), 24);
    assert!(reads.index().is_empty(), "{reads:#?}");
}

/// Versions are read ahead before the walk knows that every line has its commit.
#[tokio::test(start_paused = true)]
async fn a_damaged_version_fails_only_a_blame_that_needs_it() {
    let history = History {
        rewrite: Some(20),
        ..SHORT
    };
    let (origin, _) = Origin::new(history).await;
    let old = origin.resolve(&format!("{MAIN}~15"));
    let version = origin.resolve(&format!("{old}:{FILE}"));
    origin.damage(version).await;
    let server = origin.server(SMALL_DISK);
    let (lines, _) = server.blame(main(), FILE).await;
    let (older, _) = server.blame(Revision::Commit(old), FILE).await;
    assert_eq!(lines.unwrap(), origin.blame(FILE));
    let error = older.unwrap_err();
    assert!(is_damaged(&error, version), "{error:?}");
}

#[tokio::test(start_paused = true)]
async fn a_cancelled_blame_ends_at_once() {
    let (origin, _) = Origin::new(LONG).await;
    let path = GitPath::new(FILE).unwrap();
    for round in 0.. {
        let server = origin.server(SMALL_DISK);
        let repository = server.open().await;
        let cancel = CancellationToken::new();
        let operation = repository.operation(OperationKind::Blame, &cancel);
        let operation = operation.await.unwrap();
        let snapshot = repository.snapshot(&main(), &operation).await.unwrap();
        let started = Instant::now();
        let patience = round * DISTANCE + DISTANCE / 2;
        let stop = async {
            sleep(patience).await;
            cancel.cancel();
        };
        let blame = async {
            let blame = snapshot.blame(&path, &operation).await;
            (blame, started.elapsed())
        };
        let ((blame, elapsed), ()) = tokio::join!(blame, stop);
        if elapsed < patience {
            blame.unwrap();
            assert!(round > 2, "a blame that takes {round} rounds proves little");
            break;
        }
        let blame = operation.finish(blame).await;
        assert!(matches!(blame, Err(Error::Cancelled)), "round {round}");
        assert_eq!(elapsed, patience);
    }
}

#[tokio::test(start_paused = true)]
async fn reading_ahead_counts_as_no_logical_work() {
    let history = History {
        changes: 10,
        ..SHORT
    };
    let (origin, _) = Origin::new(history).await;
    let mut server = origin.server(SMALL_DISK);
    let plain = origin.server_without_cache();
    let limits: [Limit; 4] = [
        |limits| &mut limits.max_logical_objects,
        |limits| &mut limits.max_depth,
        |limits| &mut limits.max_entries,
        |limits| &mut limits.max_history_commits,
    ];
    for view in [OperationKind::Blame, OperationKind::PathHistory] {
        for limit in limits {
            let fitting = plain.smallest(view, limit, 1).await;
            assert!(server.fits(view, within(limit, fitting)).await);
            assert!(!server.fits(view, within(limit, fitting - 1)).await);
        }
    }
}

/// The size of the last version doesn't tell how large the ones before it are.
#[tokio::test(start_paused = true)]
async fn reading_ahead_leaves_a_walk_three_quarters_of_its_budget() {
    let limits: [Limit; 2] = [
        |limits| &mut limits.max_fetched_bytes,
        |limits| &mut limits.max_inflated_bytes,
    ];
    let view = OperationKind::Blame;
    // The walk needs one of the large versions, or all of them.
    for commits in [shrunk(8, "other"), shrunk(16, "shared")] {
        let (origin, _) = Origin::with(&commits, 0).await;
        let mut server = origin.server(SMALL_DISK);
        let plain = origin.server_without_cache();
        for limit in limits {
            let needed = plain.smallest(view, limit, 8 * 1024).await;
            assert!(server.fits(view, within(limit, needed * 4 / 3)).await);
        }
    }
}
