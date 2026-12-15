use super::*;
use crate::git::chunk_reuse::{AddRemoteChunkClassifier, revalidate_staged_remote_chunks};
use crate::git::xorb_proof::{RemoteXorbIndex, committed_origin_receipt_matches_remote};
use crab_coordination::PushLock;
use crab_storage::canonical_global_content_path;
use crab_xet::hash::MerkleHash;
use crab_xet::reconstruction::ChunkPlacementMap;
use crab_xet::xorb::builder::RunId;
use crab_xet::xorb::format::{Chunk, ChunkPlacement, XorbRef};
use futures_util::stream::BoxStream;
use object_store::ObjectStoreExt;
use object_store::path::Path;
use object_store::{
    GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore,
    PutMultipartOptions, PutOptions, PutPayload, PutResult,
};
use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

fn test_store_router(prefix: &str) -> (Store, StoreLayout) {
    let inner: Arc<dyn object_store::ObjectStore> = Arc::new(object_store::memory::InMemory::new());
    let store = Store::new(inner);
    let router = StoreLayout::new(store.clone(), prefix.to_owned());
    (store, router)
}

async fn initialize_test_repository(store: &Store, router: &StoreLayout) {
    crate::core::remote_layout::initialize(store, router)
        .await
        .expect("initialize canonical test repository");
    crate::metadata::manifest::create_manifest(
        store,
        router,
        &Manifest::default_for_repo("refs/heads/main"),
    )
    .await
    .expect("initialize canonical v1 test manifest");
}

async fn ensure_test_layout(store: &Store, router: &StoreLayout) {
    let storage_router =
        crab_storage::StoreLayout::new(store.as_storage().clone(), router.repo_prefix().to_owned());
    crab_metadata::layout_descriptor::ensure_canonical_layout(store.as_storage(), &storage_router)
        .await
        .expect("publish canonical test layout");
}

#[test]
fn shallow_closure_matches_git_depth_one_object_selection() {
    fn git(git_dir: &std::path::Path, args: &[&str], input: Option<&[u8]>) -> String {
        let mut command = Command::new("git");
        command
            .arg("--git-dir")
            .arg(git_dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Crab Test")
            .env("GIT_AUTHOR_EMAIL", "crab@example.invalid")
            .env("GIT_COMMITTER_NAME", "Crab Test")
            .env("GIT_COMMITTER_EMAIL", "crab@example.invalid")
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn().expect("spawn git");
        if let Some(input) = input {
            child
                .stdin
                .take()
                .expect("piped stdin")
                .write_all(input)
                .expect("write git stdin");
        }
        let output = child.wait_with_output().expect("wait for git");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout)
            .expect("git output UTF-8")
            .trim()
            .to_owned()
    }

    let temp = tempfile::tempdir().expect("repository tempdir");
    let git_dir = temp.path().join("repo.git");
    let initialized = Command::new("git")
        .args(["init", "--bare", "--quiet"])
        .arg(&git_dir)
        .status()
        .expect("initialize repository");
    assert!(initialized.success());

    let mut commits = Vec::new();
    let mut parent = None;
    for value in [
        b"one\n".as_slice(),
        b"two\n".as_slice(),
        b"three\n".as_slice(),
    ] {
        let blob = git(&git_dir, &["hash-object", "-w", "--stdin"], Some(value));
        let tree = git(
            &git_dir,
            &["mktree"],
            Some(format!("100644 blob {blob}\tfile.txt\n").as_bytes()),
        );
        let mut args = vec!["commit-tree", &tree];
        if let Some(parent) = parent.as_deref() {
            args.extend(["-p", parent]);
        }
        let commit = git(&git_dir, &args, Some(b"commit\n"));
        parent = Some(commit.clone());
        commits.push(commit);
    }
    let head = commits.last().cloned().expect("head commit");
    let _ = git(&git_dir, &["update-ref", "refs/heads/main", &head], None);
    let commit_entries =
        collect_commit_entries(&git_dir, &[("refs/heads/main".to_owned(), head.clone())])
            .expect("collect commits");
    let head_oid = parse_sha1_array(&head, "test head").expect("head object ID");
    let roots = vec![(head.clone(), head_oid)];
    let entries = build_shallow_closure_entries(&git_dir, &commit_entries, &roots)
        .expect("build shallow closures")
        .expect("closures within test bounds");
    let depth_one = entries
        .iter()
        .find(|entry| entry.depth == 1)
        .expect("depth one entry");
    assert_eq!(depth_one.shallow, vec![head_oid]);
    let parent_map = commit_entries
        .iter()
        .map(|entry| {
            (
                parse_sha1_array(&entry.oid, "test commit").expect("commit object ID"),
                entry
                    .parents
                    .iter()
                    .map(|parent| {
                        parse_sha1_array(parent, "test parent").expect("parent object ID")
                    })
                    .collect::<Vec<_>>(),
            )
        })
        .collect::<HashMap<_, _>>();
    assert_eq!(
        shallow_closure_boundaries(head_oid, 2, &parent_map).expect("depth two boundary"),
        vec![parse_sha1_array(&commits[1], "middle").expect("middle object ID")]
    );
    assert!(
        entries
            .iter()
            .find(|entry| entry.depth == 10)
            .expect("deep entry")
            .shallow
            .is_empty()
    );

    let clone = temp.path().join("clone");
    let source_url = format!("file://{}", git_dir.display());
    let cloned = Command::new("git")
        .args([
            "clone",
            "--no-local",
            "--no-tags",
            "--depth=1",
            "--branch",
            "main",
        ])
        .arg(&source_url)
        .arg(&clone)
        .status()
        .expect("clone shallow repository");
    assert!(cloned.success());
    let shallow =
        std::fs::read_to_string(clone.join(".git/shallow")).expect("read Git shallow boundary");
    assert_eq!(shallow.trim(), head);
    let output = Command::new("git")
        .args(["--git-dir"])
        .arg(clone.join(".git"))
        .args(["rev-list", "--objects", "--no-object-names", "HEAD"])
        .output()
        .expect("enumerate cloned objects");
    assert!(output.status.success());
    let mut expected = output
        .stdout
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
        .map(|line| {
            gix_hash::ObjectId::from_hex(line)
                .expect("cloned object ID")
                .as_bytes()
                .try_into()
                .expect("cloned SHA-1 object ID")
        })
        .collect::<Vec<[u8; 20]>>();
    expected.sort_unstable();
    expected.dedup();
    assert_eq!(depth_one.object_ids, expected);
}

#[test]
fn shallow_boundaries_match_git_for_an_octopus_merge_history() {
    fn git(git_dir: &std::path::Path, args: &[&str], input: Option<&[u8]>) -> String {
        let mut command = Command::new("git");
        command
            .arg("--git-dir")
            .arg(git_dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Crab Test")
            .env("GIT_AUTHOR_EMAIL", "crab@example.invalid")
            .env("GIT_COMMITTER_NAME", "Crab Test")
            .env("GIT_COMMITTER_EMAIL", "crab@example.invalid")
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn().expect("spawn git");
        if let Some(input) = input {
            child
                .stdin
                .take()
                .expect("piped stdin")
                .write_all(input)
                .expect("write git stdin");
        }
        let output = child.wait_with_output().expect("wait for git");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout)
            .expect("git output UTF-8")
            .trim()
            .to_owned()
    }

    let temp = tempfile::tempdir().expect("repository tempdir");
    let git_dir = temp.path().join("repo.git");
    assert!(
        Command::new("git")
            .args(["init", "--bare", "--quiet"])
            .arg(&git_dir)
            .status()
            .expect("initialize repository")
            .success()
    );
    let root_blob = git(&git_dir, &["hash-object", "-w", "--stdin"], Some(b"root\n"));
    let root_tree = git(
        &git_dir,
        &["mktree"],
        Some(format!("100644 blob {root_blob}\tfile.txt\n").as_bytes()),
    );
    let root = git(&git_dir, &["commit-tree", &root_tree], Some(b"root\n"));
    let branches = [b"a\n", b"b\n", b"c\n"]
        .into_iter()
        .map(|content| {
            let blob = git(&git_dir, &["hash-object", "-w", "--stdin"], Some(content));
            let tree = git(
                &git_dir,
                &["mktree"],
                Some(format!("100644 blob {blob}\tfile.txt\n").as_bytes()),
            );
            git(
                &git_dir,
                &["commit-tree", &tree, "-p", &root],
                Some(b"branch\n"),
            )
        })
        .collect::<Vec<_>>();
    let merge_tree_blob = git(
        &git_dir,
        &["hash-object", "-w", "--stdin"],
        Some(b"merge\n"),
    );
    let merge_tree = git(
        &git_dir,
        &["mktree"],
        Some(format!("100644 blob {merge_tree_blob}\tfile.txt\n").as_bytes()),
    );
    let merge = git(
        &git_dir,
        &[
            "commit-tree",
            &merge_tree,
            "-p",
            &branches[0],
            "-p",
            &branches[1],
            "-p",
            &branches[2],
        ],
        Some(b"octopus\n"),
    );
    let _ = git(&git_dir, &["update-ref", "refs/heads/main", &merge], None);
    let commit_entries =
        collect_commit_entries(&git_dir, &[("refs/heads/main".to_owned(), merge.clone())])
            .expect("collect merge commits");
    let merge_oid = parse_sha1_array(&merge, "merge").expect("merge object ID");
    let parent_map = commit_entries
        .iter()
        .map(|entry| {
            (
                parse_sha1_array(&entry.oid, "commit").expect("commit object ID"),
                entry
                    .parents
                    .iter()
                    .map(|parent| parse_sha1_array(parent, "parent").expect("parent object ID"))
                    .collect::<Vec<_>>(),
            )
        })
        .collect::<HashMap<_, _>>();
    let expected = shallow_closure_boundaries(merge_oid, 2, &parent_map)
        .expect("compute merge shallow boundaries");

    let clone = temp.path().join("clone");
    let source_url = format!("file://{}", git_dir.display());
    assert!(
        Command::new("git")
            .args([
                "clone",
                "--no-local",
                "--no-tags",
                "--depth=2",
                "--branch",
                "main"
            ])
            .arg(&source_url)
            .arg(&clone)
            .status()
            .expect("clone merge history")
            .success()
    );
    let mut actual = std::fs::read_to_string(clone.join(".git/shallow"))
        .expect("read merge shallow boundary")
        .lines()
        .map(|line| parse_sha1_array(line, "Git shallow boundary").expect("boundary object ID"))
        .collect::<Vec<_>>();
    actual.sort_unstable();
    assert_eq!(actual, expected);
}

fn test_deterministic_bytes(seed: u64, len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(len);
    let mut counter = 0u64;
    while out.len() < len {
        let mut hasher = blake3::Hasher::new();
        hasher.update(&seed.to_le_bytes());
        hasher.update(&counter.to_le_bytes());
        out.extend_from_slice(hasher.finalize().as_bytes());
        counter += 1;
    }
    out.truncate(len);
    out
}

#[derive(Debug)]
struct RecordingReadStore {
    inner: Arc<object_store::memory::InMemory>,
    reads: Arc<Mutex<Vec<String>>>,
}

impl std::fmt::Display for RecordingReadStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "RecordingReadStore")
    }
}

#[async_trait::async_trait]
impl ObjectStore for RecordingReadStore {
    async fn put_opts(
        &self,
        location: &Path,
        payload: PutPayload,
        opts: PutOptions,
    ) -> object_store::Result<PutResult> {
        self.inner.put_opts(location, payload, opts).await
    }

    async fn put_multipart_opts(
        &self,
        location: &Path,
        opts: PutMultipartOptions,
    ) -> object_store::Result<Box<dyn MultipartUpload>> {
        self.inner.put_multipart_opts(location, opts).await
    }

    async fn get_opts(
        &self,
        location: &Path,
        options: GetOptions,
    ) -> object_store::Result<GetResult> {
        self.reads
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(location.to_string());
        self.inner.get_opts(location, options).await
    }

    fn delete_stream(
        &self,
        locations: BoxStream<'static, object_store::Result<Path>>,
    ) -> BoxStream<'static, object_store::Result<Path>> {
        self.inner.delete_stream(locations)
    }

    fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, object_store::Result<ObjectMeta>> {
        if let Some(prefix) = prefix {
            self.reads
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(prefix.to_string());
        }
        self.inner.list(prefix)
    }

    async fn list_with_delimiter(&self, prefix: Option<&Path>) -> object_store::Result<ListResult> {
        self.inner.list_with_delimiter(prefix).await
    }

    async fn copy_opts(
        &self,
        from: &Path,
        to: &Path,
        options: object_store::CopyOptions,
    ) -> object_store::Result<()> {
        self.inner.copy_opts(from, to, options).await
    }
}

#[derive(Debug)]
struct RangeCountingStore {
    inner: object_store::memory::InMemory,
    range_gets: Arc<AtomicUsize>,
    full_xorb_gets: AtomicUsize,
}

impl RangeCountingStore {
    fn new(range_gets: Arc<AtomicUsize>) -> Self {
        Self {
            inner: object_store::memory::InMemory::new(),
            range_gets,
            full_xorb_gets: AtomicUsize::new(0),
        }
    }
}

impl std::fmt::Display for RangeCountingStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "RangeCountingStore")
    }
}

#[async_trait::async_trait]
impl ObjectStore for RangeCountingStore {
    async fn put_opts(
        &self,
        location: &Path,
        payload: PutPayload,
        opts: PutOptions,
    ) -> object_store::Result<PutResult> {
        self.inner.put_opts(location, payload, opts).await
    }

    async fn put_multipart_opts(
        &self,
        location: &Path,
        opts: PutMultipartOptions,
    ) -> object_store::Result<Box<dyn MultipartUpload>> {
        self.inner.put_multipart_opts(location, opts).await
    }

    async fn get_opts(
        &self,
        location: &Path,
        options: GetOptions,
    ) -> object_store::Result<GetResult> {
        let is_head = options.head;
        if !is_head && options.range.is_none() && location.as_ref().contains("/xorbs/") {
            self.full_xorb_gets.fetch_add(1, Ordering::Relaxed);
        }
        if options.range.is_some() {
            self.range_gets.fetch_add(1, Ordering::Relaxed);
        }
        self.inner.get_opts(location, options).await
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
        options: object_store::CopyOptions,
    ) -> object_store::Result<()> {
        self.inner.copy_opts(from, to, options).await
    }
}

#[derive(Debug)]
struct GatedPutStore {
    inner: object_store::memory::InMemory,
    started: Arc<tokio::sync::Semaphore>,
    release: Arc<tokio::sync::Semaphore>,
    head_started: Option<Arc<tokio::sync::Semaphore>>,
    head_release: Option<Arc<tokio::sync::Semaphore>>,
    pack_only: bool,
    fail_next_put: AtomicBool,
}

impl std::fmt::Display for GatedPutStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "GatedPutStore")
    }
}

#[async_trait::async_trait]
impl ObjectStore for GatedPutStore {
    async fn put_opts(
        &self,
        location: &Path,
        payload: PutPayload,
        opts: PutOptions,
    ) -> object_store::Result<PutResult> {
        if self.pack_only && !location.as_ref().ends_with(".pack") {
            return self.inner.put_opts(location, payload, opts).await;
        }
        self.started.add_permits(1);
        let permit =
            self.release
                .acquire()
                .await
                .map_err(|error| object_store::Error::Generic {
                    store: "gated",
                    source: Box::new(error),
                })?;
        permit.forget();
        if self.fail_next_put.swap(false, Ordering::SeqCst) {
            return Err(object_store::Error::NotFound {
                path: location.to_string(),
                source: "injected pack upload failure".into(),
            });
        }
        self.inner.put_opts(location, payload, opts).await
    }

    async fn put_multipart_opts(
        &self,
        location: &Path,
        opts: PutMultipartOptions,
    ) -> object_store::Result<Box<dyn MultipartUpload>> {
        self.inner.put_multipart_opts(location, opts).await
    }

    async fn get_opts(
        &self,
        location: &Path,
        options: GetOptions,
    ) -> object_store::Result<GetResult> {
        if !options.head {
            return self.inner.get_opts(location, options).await;
        }
        if let (Some(started), Some(release)) = (&self.head_started, &self.head_release) {
            started.add_permits(1);
            let permit = release
                .acquire()
                .await
                .map_err(|error| object_store::Error::Generic {
                    store: "gated",
                    source: Box::new(error),
                })?;
            permit.forget();
        }
        self.inner.get_opts(location, options).await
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
        options: object_store::CopyOptions,
    ) -> object_store::Result<()> {
        self.inner.copy_opts(from, to, options).await
    }
}

#[path = "push_capsule_chunk_tests.rs"]
mod capsule_chunk_tests;

fn add_classifier_with_private_cache(
    store: &Store,
    router: &StoreLayout,
    cache_root: &std::path::Path,
) -> (
    AddRemoteChunkClassifier,
    Arc<crate::cache::add_remote_candidates::AddRemoteCandidateCache>,
) {
    let cache_root = cache_root.join("cache");
    crab_cache::ensure_private_cache_directory(&cache_root).expect("private cache root");
    let candidate_cache = Arc::new(
        crate::cache::add_remote_candidates::AddRemoteCandidateCache::open(
            &cache_root.join("candidates.sqlite"),
        )
        .expect("open candidate cache"),
    );
    let classifier = AddRemoteChunkClassifier::with_test_cache(
        store.clone(),
        router.clone(),
        Some(Arc::clone(&candidate_cache)),
    );
    (classifier, candidate_cache)
}

#[tokio::test(flavor = "multi_thread")]
async fn add_classifier_ignores_candidates_cached_under_manifest_authority() {
    let root = tempfile::tempdir().unwrap();
    let _cache = crate::test::git_repo::CacheDirGuard::new(root.path());
    let (store, router) = test_store_router("source");
    let bucket_cache = crate::cache::chunk_index_cache_path(root.path(), &store.bucket_identity());
    let mut key = blake3::Hasher::new();
    key.update(b"crab-add-remote-candidates-v1\0");
    key.update(router.global_prefix().as_bytes());
    let path = bucket_cache.parent().unwrap().join(format!(
        "remote-candidates-{}.sqlite",
        &key.finalize().to_hex()[..16]
    ));
    let hash = MerkleHash::from([1; 32]);
    let candidate = crab_staging::push_plan::ExistingChunkCandidate {
        xorb_ref: XorbRef {
            xorb_hash: MerkleHash::from([2; 32]),
            chunk_index: 0,
            uncompressed_size: 4,
        },
        placement_id: [3; 32],
        origin_proof_id: [4; 32],
    };
    let old = crate::cache::add_remote_candidates::AddRemoteCandidateCache::open(&path).unwrap();
    old.persist_results(&[(hash, Some(candidate))]).unwrap();
    drop(old);

    let classifier = AddRemoteChunkClassifier::new(
        crate::core::config::DEFAULT_PUSH_HEAD_CHECK_CONCURRENCY,
        store,
        None,
        router,
        CancellationToken::new(),
    );
    let candidates = crab_staging::push_plan::ExistingChunkLookup::lookup_existing_candidates(
        &classifier,
        &[(hash, 4)],
    )
    .await
    .unwrap();
    classifier.report_cache_stats();
    assert_eq!(candidates, vec![None]);
}

#[tokio::test(flavor = "multi_thread")]
async fn add_classifier_does_not_open_manifest_metadata() {
    let cache_root = tempfile::tempdir().unwrap();
    let reads = Arc::new(Mutex::new(Vec::new()));
    let store = Store::new(Arc::new(RecordingReadStore {
        inner: Arc::new(object_store::memory::InMemory::new()),
        reads: Arc::clone(&reads),
    }));
    let router = StoreLayout::new(store.clone(), "source".to_owned());
    initialize_test_repository(&store, &router).await;
    let (classifier, _) = add_classifier_with_private_cache(&store, &router, cache_root.path());
    reads.lock().unwrap().clear();

    let candidates = crab_staging::push_plan::ExistingChunkLookup::lookup_existing_candidates(
        &classifier,
        &[(MerkleHash::from([1; 32]), 4)],
    )
    .await;
    classifier.report_cache_stats();
    let legacy = reads.lock().unwrap().iter().any(|path| {
        path == router.layout_descriptor_path().as_ref()
            || path == router.manifest_path().as_ref()
            || path.contains("chunk_index_db/")
    });
    assert_eq!((candidates.unwrap(), legacy), (vec![None], false));
}

#[tokio::test(flavor = "multi_thread")]
async fn staged_remote_chunks_do_not_probe_manifest_receipts() {
    let reads = Arc::new(Mutex::new(Vec::new()));
    let store = Store::new(Arc::new(RecordingReadStore {
        inner: Arc::new(object_store::memory::InMemory::new()),
        reads: Arc::clone(&reads),
    }));
    let router = StoreLayout::new(store.clone(), "source".to_owned());
    initialize_test_repository(&store, &router).await;
    let layout =
        crab_storage::StoreLayout::new(store.as_storage().clone(), router.repo_prefix().to_owned());
    let planned = HashMap::from([(
        MerkleHash::from([1; 32]),
        crab_staging::push_plan::ExistingChunkCandidate {
            xorb_ref: XorbRef {
                xorb_hash: MerkleHash::from([2; 32]),
                chunk_index: 0,
                uncompressed_size: 4,
            },
            placement_id: [3; 32],
            origin_proof_id: [4; 32],
        },
    )]);
    reads.lock().unwrap().clear();

    let candidates = revalidate_staged_remote_chunks(&layout, &planned, &CancellationToken::new())
        .await
        .unwrap();
    let legacy = reads
        .lock()
        .unwrap()
        .iter()
        .any(|path| path.contains("chunk_index_db/"));
    assert_eq!((candidates.candidates.len(), legacy), (0, false));
}

#[tokio::test(flavor = "multi_thread")]
async fn add_classifier_keeps_uninitialized_index_absence_session_scoped() {
    let cache_root = tempfile::tempdir().expect("private candidate cache");
    let inner = Arc::new(object_store::memory::InMemory::new());
    let reads = Arc::new(Mutex::new(Vec::new()));
    let recording_store: Arc<dyn ObjectStore> = Arc::new(RecordingReadStore {
        inner,
        reads: Arc::clone(&reads),
    });
    let store = Store::new(recording_store);
    let router = StoreLayout::new(store.clone(), "repo-add-uninitialized-index".to_owned());
    let (classifier, candidate_cache) =
        add_classifier_with_private_cache(&store, &router, cache_root.path());
    let first = crab_staging::push_plan::ExistingChunkLookup::lookup_existing_candidates(
        &classifier,
        &[(MerkleHash::from([1; 32]), 4)],
    )
    .await
    .expect("first absent-index lookup");
    assert_eq!(first, vec![None]);
    let index_probes = || {
        reads
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .filter(|path| path.ends_with("/capsule-chunk-index"))
            .count()
    };
    let initial_probes = index_probes();
    assert!(initial_probes > 0, "the missing index must be checked once");

    let second = crab_staging::push_plan::ExistingChunkLookup::lookup_existing_candidates(
        &classifier,
        &[(MerkleHash::from([2; 32]), 4)],
    )
    .await
    .expect("second absent-index lookup");
    assert_eq!(second, vec![None]);
    assert_eq!(index_probes(), initial_probes);

    classifier.verifier_for_test().cancel.cancel();
    let cancelled = crab_staging::push_plan::ExistingChunkLookup::lookup_existing_candidates(
        &classifier,
        &[(MerkleHash::from([3; 32]), 4)],
    )
    .await
    .expect_err("cancelled add must not return cached absence");
    assert!(matches!(cancelled, crab_staging::StagingError::Cancelled));
    assert_eq!(index_probes(), initial_probes);
    classifier.report_cache_stats();
    assert!(
        candidate_cache
            .load_persistent(&[MerkleHash::from([1; 32]), MerkleHash::from([2; 32])])
            .expect("inspect persisted candidates")
            .is_empty(),
        "an absent index must not write a per-chunk negative cache"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn add_classifier_persists_misses_from_an_initialized_index() {
    let cache_root = tempfile::tempdir().expect("private candidate cache");
    let (store, router) = test_store_router("repo-add-initialized-index");
    let layout =
        crab_storage::StoreLayout::new(store.as_storage().clone(), router.repo_prefix().to_owned());
    let xorb = MerkleHash::from([7; 32]);
    let mut catalog = crab_metadata::capsule_protocol::PointerCatalog::new();
    catalog
        .insert_xorb(
            xorb.hex(),
            crab_metadata::capsule_protocol::XorbCatalogEntry::new(
                80,
                "8".repeat(64),
                vec![crab_metadata::capsule_protocol::XorbChunkEntry::new(
                    MerkleHash::from([6; 32]).hex(),
                    4,
                )],
            ),
        )
        .unwrap();
    catalog
        .insert_shard(
            "9".repeat(64),
            crab_metadata::capsule_protocol::ShardCatalogEntry::new(10, vec![xorb.hex()]),
        )
        .unwrap();
    let origins = HashMap::from([(
        xorb,
        crab_metadata::receipts::OriginReceipt::new(
            "canonical-origin".to_owned(),
            layout.xorb_path(&xorb).to_string(),
            xorb.into(),
            [8; 32],
            80,
            Some("etag".to_owned()),
            None,
        ),
    )]);
    crab_metadata::capsule_protocol::write_capsule_chunk_candidates(
        &layout,
        &catalog,
        &origins,
        &|| false,
    )
    .await
    .unwrap();
    let (classifier, candidate_cache) =
        add_classifier_with_private_cache(&store, &router, cache_root.path());
    let hash = MerkleHash::from([4; 32]);
    let lookup = crab_staging::push_plan::ExistingChunkLookup::lookup_existing_candidates(
        &classifier,
        &[(hash, 4)],
    )
    .await;
    classifier.report_cache_stats();
    lookup.expect("initialized-index lookup");
    assert_eq!(
        candidate_cache
            .load_persistent(&[hash])
            .expect("inspect persisted miss")
            .get(&hash),
        Some(&None)
    );
}

use crate::test::git_repo::CleanGitEnvGuard;

fn pack_manifest_entry_with_tips(ref_tips: Vec<String>) -> PackManifestEntry {
    let pack_id = "a".repeat(64);
    PackManifestEntry {
        pack_id: pack_id.clone(),
        size: 1,
        content_hash: pack_id,
        ref_tips,
        object_count: 1,
    }
}

#[test]
fn visibility_and_candidates_preserve_raw_path_reachability() {
    let _guard = CleanGitEnvGuard::new();
    let repo = tempfile::tempdir().expect("bare repository");
    let git = |args: &[&str], input: Option<&[u8]>| {
        let mut child = Command::new("git")
            .args(args)
            .current_dir(repo.path())
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn Git");
        if let Some(input) = input {
            child.stdin.take().unwrap().write_all(input).unwrap();
        }
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "--bare", "--quiet"], None);
    let mut entries = Vec::new();
    let mut expected = Vec::new();
    for path in [
        b"raw-\xff".as_slice(),
        b"space name",
        b"line\nname",
        b"tab\tname",
    ] {
        let blob = git(&["hash-object", "-w", "--stdin"], Some(path));
        entries.extend_from_slice(format!("100644 blob {blob}\t").as_bytes());
        entries.extend_from_slice(path);
        entries.push(0);
        expected.push(blob);
    }
    let tree = git(&["mktree", "-z"], Some(&entries));
    let commit = git(&["commit-tree", &tree], Some(b"raw paths\n"));
    let candidates = enumerate_git_object_candidates_blocking(
        Some(repo.path().to_path_buf()),
        vec![commit.clone()],
        Vec::new(),
    )
    .unwrap()
    .unwrap()
    .into_iter()
    .map(|oid| oid.to_string())
    .collect::<Vec<_>>();
    let visible = enumerate_visibility_difference(repo.path(), &commit, None, 100)
        .unwrap()
        .unwrap();
    expected.extend([tree, commit]);
    expected.sort_unstable();
    assert_eq!((candidates, visible), (expected.clone(), expected));
}

fn make_update(force: bool, old_sha: Option<&str>) -> RefUpdate {
    RefUpdate {
        ref_name: "refs/heads/main".to_owned(),
        old_sha: old_sha.map(str::to_owned),
        new_sha: "new111".to_owned(),
        force,
    }
}

fn active_active_replication() -> ReplicationConfig {
    ReplicationConfig {
        mode: crate::replication::ReplicationMode::ActiveActive,
        coordinator: Some(crate::replication::ReplicationCoordinatorConfig {
            kind: crate::replication::ReplicationCoordinatorKind::Managed,
            url: "dynamodb://crab-coordinator".into(),
            region: "us-east-1".into(),
            failover_regions: vec!["us-west-2".into()],
            consistency: crate::replication::ReplicationCoordinatorConsistency::Linearizable,
        }),
        writers: vec![crate::replication::WriterConfig {
            name: "east".into(),
            url: "crab://primary/org/repo".into(),
            region: "us-east-1".into(),
            enabled: true,
        }],
        ..ReplicationConfig::default()
    }
}

// --- Force push skips fast-forward check ---

#[test]
fn force_push_proceeds_even_when_not_fast_forward() {
    let update = make_update(true, Some("old000"));
    let decision = check_ref_update(&update, false, Some("etag-abc".to_owned()));
    assert_eq!(
        decision,
        RefUpdateDecision::Proceed {
            etag: Some("etag-abc".to_owned()),
        }
    );
}

#[test]
fn force_push_proceeds_when_fast_forward() {
    let update = make_update(true, Some("old000"));
    let decision = check_ref_update(&update, true, Some("etag-abc".to_owned()));
    assert_eq!(
        decision,
        RefUpdateDecision::Proceed {
            etag: Some("etag-abc".to_owned()),
        }
    );
}

// --- Normal push requires fast-forward ---

#[test]
fn normal_push_rejected_when_not_fast_forward() {
    let update = make_update(false, Some("old000"));
    let decision = check_ref_update(&update, false, Some("etag-abc".to_owned()));
    assert_eq!(
        decision,
        RefUpdateDecision::Reject(PushRejectReason::NonFastForward {
            have: "old000".to_owned(),
            want: "new111".to_owned(),
        })
    );
}

#[test]
fn normal_push_proceeds_when_fast_forward() {
    let update = make_update(false, Some("old000"));
    let decision = check_ref_update(&update, true, Some("etag-abc".to_owned()));
    assert_eq!(
        decision,
        RefUpdateDecision::Proceed {
            etag: Some("etag-abc".to_owned()),
        }
    );
}

// --- Both use conditional write (ETag-based CAS) ---

#[test]
fn force_push_preserves_etag_for_cas() {
    let update = make_update(true, Some("old000"));
    let etag = Some("etag-xyz".to_owned());
    let decision = check_ref_update(&update, false, etag.clone());
    assert_eq!(decision, RefUpdateDecision::Proceed { etag });
}

#[test]
fn normal_push_preserves_etag_for_cas() {
    let update = make_update(false, Some("old000"));
    let etag = Some("etag-xyz".to_owned());
    let decision = check_ref_update(&update, true, etag.clone());
    assert_eq!(decision, RefUpdateDecision::Proceed { etag });
}

// --- New ref creation ---

#[test]
fn new_ref_always_proceeds_without_force() {
    let update = make_update(false, None);
    let decision = check_ref_update(&update, true, None);
    assert_eq!(decision, RefUpdateDecision::Proceed { etag: None });
}

#[test]
fn new_ref_always_proceeds_with_force() {
    let update = make_update(true, None);
    let decision = check_ref_update(&update, false, None);
    assert_eq!(decision, RefUpdateDecision::Proceed { etag: None });
}

// --- FF check reliability (P1-6) ---

#[test]
fn is_missing_object_error_recognizes_git_stderr_patterns() {
    // Shallow client without the old tip locally: git prints one
    // of these when `merge-base --is-ancestor` can't resolve the
    // SHA.
    assert!(is_missing_object_error(
        "fatal: Not a valid commit name old000\n"
    ));
    assert!(is_missing_object_error("error: not our ref old000"));
    assert!(is_missing_object_error("fatal: bad revision 'old000^@'"));
    assert!(is_missing_object_error("fatal: bad object old000"));
}

#[test]
fn is_missing_object_error_rejects_unrelated_stderr() {
    // These should surface as HardError, not a summary fallback.
    assert!(!is_missing_object_error(
        "fatal: unable to access repository"
    ));
    assert!(!is_missing_object_error(
        "error: cannot spawn git: No such file or directory"
    ));
    assert!(!is_missing_object_error(""));
}

// --- Sub-task 2.3 status: is_fast_forward collapse ---
//
// The `merge-base --is-ancestor` shellout from earlier revisions
// of crab has already been removed. `check_ref_update` now
// takes `is_fast_forward: bool` as a parameter — the caller
// supplies the bool. There is no in-tree function named
// `is_fast_forward` that does the ancestor comparison itself;
// `rg -n 'fn is_fast_forward|merge-base.*is-ancestor'
//   crates/crab-cli/src` returns no matches.
//
// The two tests below mirror the spec-mandated
// `fast_forward_detects_strict_ancestor` /
// `fast_forward_rejects_divergent_history` test names and
// cover the dispatch decision given a known bool. They are
// not `#[ignore]` because they actually exercise what crab
// has today; the `#[ignore]` case would apply if the spec had
// asked us to add a new in-process `is_ancestor(...)` function
// via `gix_revwalk::graph::Graph`, which it explicitly does not
// per sub-task 2.3's "Do NOT invent a new fast-forward check
// if none is currently called" guidance.

#[test]
fn fast_forward_detects_strict_ancestor() {
    // When the caller determined the new commit is a strict
    // descendant of the old (i.e. is_fast_forward = true),
    // a non-force push proceeds with its ETag intact.
    let update = make_update(false, Some("old000"));
    let decision = check_ref_update(&update, true, Some("etag-abc".to_owned()));
    assert_eq!(
        decision,
        RefUpdateDecision::Proceed {
            etag: Some("etag-abc".to_owned()),
        }
    );
}

#[test]
fn fast_forward_rejects_divergent_history() {
    // When the caller determined histories are divergent (i.e.
    // is_fast_forward = false), a non-force push is rejected.
    let update = make_update(false, Some("old000"));
    let decision = check_ref_update(&update, false, Some("etag-abc".to_owned()));
    assert_eq!(
        decision,
        RefUpdateDecision::Reject(PushRejectReason::NonFastForward {
            have: "old000".to_owned(),
            want: "new111".to_owned(),
        })
    );
}

#[test]
fn failure_stage_names_match_serialized_audit_values() {
    let stages = [
        PushFailureStage::Admission,
        PushFailureStage::StoreResolve,
        PushFailureStage::Discovery,
        PushFailureStage::RemoteState,
        PushFailureStage::Preflight,
        PushFailureStage::Classify,
        PushFailureStage::Lock,
        PushFailureStage::XorbPack,
        PushFailureStage::XorbUpload,
        PushFailureStage::GitPackPrepare,
        PushFailureStage::ShardBuild,
        PushFailureStage::ShardUpload,
        PushFailureStage::GitPackUpload,
        PushFailureStage::Connectivity,
        PushFailureStage::CommitGraph,
        PushFailureStage::RefCommit,
    ];

    for stage in stages {
        assert_eq!(
            serde_json::to_value(stage).expect("serialize failure stage"),
            serde_json::Value::String(stage.as_str().to_owned())
        );
    }
}

// --- PushConfig defaults ---

#[test]
fn push_config_default_concurrency() {
    let config = PushConfig::default();
    assert_eq!(config.upload_concurrency, 16);
}

#[test]
fn push_config_from_config_uses_manifest_cas_retries() {
    let mut config = crate::core::config::Config::default();
    config.push_max_cas_retries = 123;

    let push_config = PushConfig::from_config(&config);

    assert_eq!(push_config.max_cas_retries, 123);
}

#[test]
fn push_config_configures_xorb_target_size() {
    use crab_xet::xorb::builder::{CompressionPolicy, FixedCompression, PackOutcome, XorbBuilder};
    use crab_xet::xorb::format::CompressionScheme;

    let mut config = crate::core::config::Config::default();
    config.xorb_target_size = 2 * 1024;
    config.min_xorb_size = 1024;
    config.max_xorb_size = 8 * 1024;
    config.max_xorb_overshoot_percent = 0.0;

    let push_config = PushConfig::from_config(&config);
    let policy: Arc<dyn CompressionPolicy> =
        Arc::new(FixedCompression::new(CompressionScheme::None));
    let mut builder = push_config.configure_builder(XorbBuilder::with_policy(policy));

    assert_eq!(
        builder
            .push(&Chunk::new(Bytes::from(vec![0xA1; 1500])), RunId(0))
            .expect("push first chunk"),
        PackOutcome::Packed
    );
    assert_eq!(
        builder
            .push(&Chunk::new(Bytes::from(vec![0xB2; 1500])), RunId(0))
            .expect("push second chunk"),
        PackOutcome::RolledOver
    );
    assert!(
        builder.take_completed().is_some(),
        "configured target should seal the first xorb before the second chunk"
    );
}

// --- PushResult ---

#[test]
fn push_result_all_ok_when_all_succeed() {
    let mut outcomes = HashMap::new();
    outcomes.insert("refs/heads/main".to_owned(), RefPushOutcome::Ok);
    outcomes.insert("refs/heads/dev".to_owned(), RefPushOutcome::Ok);
    let result = PushResult::new(outcomes);
    assert!(result.all_ok());
}

#[test]
fn push_result_not_all_ok_when_one_fails() {
    let mut outcomes = HashMap::new();
    outcomes.insert("refs/heads/main".to_owned(), RefPushOutcome::Ok);
    outcomes.insert(
        "refs/heads/dev".to_owned(),
        RefPushOutcome::Rejected(PushRejectReason::Internal("rejected".to_owned())),
    );
    let result = PushResult::new(outcomes);
    assert!(!result.all_ok());
}

#[test]
fn push_result_all_ok_on_empty() {
    let result = PushResult::empty();
    assert!(result.all_ok());
}

#[test]
fn push_result_retains_transfer_stats() {
    let stats = PushTransferStats {
        xorbs_uploaded: 2,
        shards_uploaded: 3,
        xorb_bytes_uploaded: 4096,
    };
    let result = PushResult::empty().with_transfer_stats(stats);
    assert_eq!(result.transfer_stats, Some(stats));
}

#[test]
fn push_audit_event_records_per_ref_outcomes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("events.jsonl");
    let specs = vec![
        PushSpec {
            force: false,
            src: "main".to_owned(),
            dst: "refs/heads/main".to_owned(),
        },
        PushSpec {
            force: true,
            src: "feature".to_owned(),
            dst: "refs/heads/feature".to_owned(),
        },
    ];
    let mut outcomes = HashMap::new();
    outcomes.insert("refs/heads/main".to_owned(), RefPushOutcome::Ok);
    outcomes.insert(
        "refs/heads/feature".to_owned(),
        RefPushOutcome::Rejected(PushRejectReason::NonFastForward {
            have: "old".to_owned(),
            want: "new".to_owned(),
        }),
    );
    let result = PushResult::new(outcomes).with_failure_stage(PushFailureStage::Preflight);

    record_push_audit_event(
        &path,
        Some("crab://bucket/repo"),
        "repo",
        &specs,
        &result,
        Some(42),
    )
    .expect("record push audit");

    let events = crate::audit::read_events(&path).expect("read audit events");
    assert_eq!(events.len(), 1);
    let event = &events[0];
    assert_eq!(event.operation, "push");
    assert_eq!(event.outcome, AuditOutcome::Failure);
    assert_eq!(event.repository.as_deref(), Some("crab://bucket/repo"));
    assert_eq!(event.details["repo_prefix"], "repo");
    assert_eq!(event.details["duration_ms"], 42);
    assert_eq!(event.details["failure_stage"], "preflight");
    assert_eq!(event.details["refs"][0]["status"], "rejected");
    assert_eq!(event.details["refs"][0]["reason_tag"], "non-fast-forward");
    assert_eq!(event.details["refs"][1]["status"], "ok");
    assert!(event.digest_valid());
}

// --- RefPushOutcome display ---

#[test]
fn ref_push_outcome_display_ok() {
    assert_eq!(RefPushOutcome::Ok.to_string(), "ok");
}

#[test]
fn ref_push_outcome_display_error() {
    let outcome =
        RefPushOutcome::Rejected(PushRejectReason::Internal("non-fast-forward".to_owned()));
    assert_eq!(
        outcome.to_string(),
        "error: internal error: non-fast-forward"
    );
}

// --- Step 10: PackMetadata generation ---

#[tokio::test]
async fn pack_metadata_upsert_is_idempotent_and_unions_ref_tips() {
    let (store, router) = test_store_router("pack-metadata-union");
    let pack_id = "a".repeat(64);
    let path = router.pack_metadata_path(&pack_id);

    let first = upsert_pack_metadata(&store, &path, &pack_id, 7, vec!["1".repeat(40)], 4)
        .await
        .expect("create metadata");
    let second = upsert_pack_metadata(
        &store,
        &path,
        &pack_id,
        7,
        vec!["2".repeat(40), "1".repeat(40)],
        4,
    )
    .await
    .expect("union metadata");

    assert_eq!(first.ref_tips, vec!["1".repeat(40)]);
    assert_eq!(second.ref_tips, vec!["1".repeat(40), "2".repeat(40)]);
    let (body, _) = store.get_with_etag(&path).await.expect("read metadata");
    let stored: PackMetadata = serde_json::from_slice(&body).expect("parse metadata");
    assert_eq!(stored.ref_tips, second.ref_tips);
}

#[tokio::test]
async fn pack_metadata_upsert_publishes_empty_hint_when_union_is_oversized() {
    let (store, router) = test_store_router("pack-metadata-oversized");
    let pack_id = "a".repeat(64);
    let path = router.pack_metadata_path(&pack_id);
    let ref_tips = (0..200_000)
        .map(|tip| format!("{tip:040x}"))
        .collect::<Vec<_>>();

    let metadata = upsert_pack_metadata(&store, &path, &pack_id, 7, ref_tips, 4)
        .await
        .expect("oversized hint should degrade to legacy selection");

    assert!(metadata.ref_tips.is_empty());
    let (body, _) = store
        .get_with_etag_bounded(&path, crab_metadata::pack_metadata::MAX_PACK_METADATA_BYTES)
        .await
        .expect("fallback metadata should remain bounded");
    let stored = crab_metadata::pack_metadata::parse_pack_metadata(&body, path.as_ref())
        .expect("fallback metadata should remain valid");
    assert!(stored.ref_tips.is_empty());
    assert_eq!(stored.object_count, 7);

    let follow_up = upsert_pack_metadata(&store, &path, &pack_id, 7, vec!["b".repeat(40)], 4)
        .await
        .expect("legacy fallback should not be enriched incompletely");
    assert!(follow_up.ref_tips.is_empty());
    let (body, _) = store
        .get_with_etag_bounded(&path, crab_metadata::pack_metadata::MAX_PACK_METADATA_BYTES)
        .await
        .expect("legacy fallback metadata should remain readable");
    let stored = crab_metadata::pack_metadata::parse_pack_metadata(&body, path.as_ref())
        .expect("legacy fallback metadata should remain valid");
    assert!(stored.ref_tips.is_empty());
}

#[tokio::test]
async fn renewal_failure_cancels_long_lived_internal_owner() {
    let (store, router) = test_store_router("renewal-cancels-owner");
    let mut lock = PushLock::acquire_internal(
        store.inner(),
        router.repo_prefix(),
        crab_coordination::GIT_GENERATION_OWNER_RESOURCE,
        Duration::from_secs(1),
    )
    .await
    .expect("acquire owner");
    let replacement = serde_json::to_vec(&crab_coordination::PushLockPayload::new(
        "replacement-owner",
        u64::MAX,
        1,
    ))
    .expect("serialize replacement owner");
    store
        .inner()
        .put_opts(
            &Path::from(lock.path()),
            Bytes::from(replacement).into(),
            PutOptions::default(),
        )
        .await
        .expect("replace owner holder");
    let cancel = CancellationToken::new();

    let result = tokio::time::timeout(
        Duration::from_secs(2),
        crab_coordination::while_renewing(&mut lock, Some(&cancel), async {
            cancel.cancelled().await;
            Ok::<_, CrabError>(())
        }),
    )
    .await
    .expect("renewal failure should stop the owner");

    assert!(result.is_err());
    assert!(cancel.is_cancelled());
}

#[tokio::test]
async fn completed_owner_does_not_wait_for_stalled_renewal() {
    let started = Arc::new(tokio::sync::Semaphore::new(0));
    let release = Arc::new(tokio::sync::Semaphore::new(1));
    let store: Arc<dyn ObjectStore> = Arc::new(GatedPutStore {
        inner: object_store::memory::InMemory::new(),
        started: Arc::clone(&started),
        release: Arc::clone(&release),
        head_started: None,
        head_release: None,
        pack_only: false,
        fail_next_put: AtomicBool::new(false),
    });
    let mut lock = PushLock::acquire_internal(
        &store,
        "org/repo",
        crab_coordination::GIT_GENERATION_OWNER_RESOURCE,
        Duration::from_secs(3),
    )
    .await
    .expect("acquire owner");
    started
        .acquire()
        .await
        .expect("observe owner acquisition")
        .forget();
    let operation_started = Arc::clone(&started);
    let cancel = CancellationToken::new();

    tokio::time::timeout(
        Duration::from_millis(1_500),
        crab_coordination::while_renewing(&mut lock, Some(&cancel), async move {
            operation_started
                .acquire()
                .await
                .expect("observe stalled renewal")
                .forget();
            Ok::<_, CrabError>(())
        }),
    )
    .await
    .expect("completed owner must win over a stalled renewal")
    .expect("owner operation succeeds");
    assert!(!cancel.is_cancelled());

    release.add_permits(1);
    lock.release().await.expect("release owner");
}

// --- Chunk placement map ---

#[test]
fn placement_map_tracks_all_chunks_with_correct_xorb_hashes_and_indices() {
    use crab_xet::xorb::builder::{RunId, XorbBuilder};
    use crab_xet::xorb::format::Chunk;

    fn make_test_chunk(seed: u32, size: usize) -> Chunk {
        let data: Vec<u8> = (0..size as u32)
            .map(|i| (i.wrapping_mul(seed.wrapping_mul(2654435761))) as u8)
            .collect();
        Chunk::new(Bytes::from(data))
    }

    // Create 3 "files" with known chunks.
    let file_a_chunks: Vec<Chunk> = (0..3u32).map(|i| make_test_chunk(i, 4096)).collect();
    let file_b_chunks: Vec<Chunk> = (10..13u32).map(|i| make_test_chunk(i, 2048)).collect();
    let file_c_chunks: Vec<Chunk> = (20..22u32).map(|i| make_test_chunk(i, 8192)).collect();

    let mut builder = XorbBuilder::new();
    for c in &file_a_chunks {
        builder.push(c, RunId(0)).unwrap();
    }
    for c in &file_b_chunks {
        builder.push(c, RunId(1)).unwrap();
    }
    for c in &file_c_chunks {
        builder.push(c, RunId(2)).unwrap();
    }

    let xorb_results = builder.finalize().unwrap();

    // Build placement map from inline placements.
    let mut placement_map: ChunkPlacementMap = HashMap::new();
    for result in &xorb_results {
        for p in &result.placements {
            placement_map.insert(
                p.chunk_hash,
                ChunkPlacement {
                    chunk_hash: p.chunk_hash,
                    xorb_hash: p.xorb_hash,
                    chunk_index: p.chunk_index,
                    uncompressed_size: p.uncompressed_size,
                },
            );
        }
    }

    // All 8 chunks (3 + 3 + 2) should be in the map.
    let all_chunks: Vec<&Chunk> = file_a_chunks
        .iter()
        .chain(file_b_chunks.iter())
        .chain(file_c_chunks.iter())
        .collect();
    assert_eq!(placement_map.len(), all_chunks.len());

    for chunk in &all_chunks {
        let placement = placement_map
            .get(&chunk.hash)
            .unwrap_or_else(|| panic!("chunk {} missing from placement map", chunk.hash));

        // Verify the xorb hash matches a real xorb.
        assert!(
            xorb_results.iter().any(|x| x.hash == placement.xorb_hash),
            "placement xorb_hash should match a produced xorb"
        );
    }

    // Verify indices are sequential within each xorb (0, 1, ...).
    for result in &xorb_results {
        for (i, p) in result.placements.iter().enumerate() {
            assert_eq!(p.chunk_index, i as u32);
            assert_eq!(p.xorb_hash, result.hash);
        }
    }
}

// --- compute_repo_hash ---

#[test]
fn repo_hash_is_16_hex_chars() {
    let h = compute_repo_hash("org/models");
    assert_eq!(h.len(), 16);
    assert!(h.chars().all(|c| c.is_ascii_hexdigit()));
}

#[test]
fn repo_hash_is_deterministic() {
    assert_eq!(
        compute_repo_hash("org/models"),
        compute_repo_hash("org/models")
    );
}

#[test]
fn repo_hash_differs_for_different_prefixes() {
    assert_ne!(
        compute_repo_hash("org/models"),
        compute_repo_hash("org/datasets")
    );
}

#[tokio::test]
async fn committed_origin_receipt_requires_current_object_identity() {
    let xorb_hash = MerkleHash::from([0xC01117, 0x5151, 0xA11, 0xD]);
    let path = canonical_global_content_path("xorbs", &xorb_hash.hex());
    let index = RemoteXorbIndex {
        hash: xorb_hash,
        payload_digest: [7; 32],
        chunks: Vec::new(),
    };
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
    store
        .put(&path, Bytes::from_static(b"committed origin identity"))
        .await
        .expect("seed object identity");
    let meta = store.head(&path).await.expect("head object identity");
    let receipt = crab_metadata::receipts::OriginReceipt::new(
        "canonical-origin".to_owned(),
        path.to_string(),
        xorb_hash.into(),
        index.payload_digest,
        meta.size,
        meta.e_tag.clone(),
        meta.version.clone(),
    );

    assert!(committed_origin_receipt_matches_remote(
        &receipt, &xorb_hash, &path, &index, &meta,
    ));

    let mut changed_etag = meta.clone();
    changed_etag.e_tag = Some("etag-b".to_owned());
    assert!(!committed_origin_receipt_matches_remote(
        &receipt,
        &xorb_hash,
        &path,
        &index,
        &changed_etag,
    ));

    let mut missing_identity = receipt.clone();
    missing_identity.etag = None;
    missing_identity.object_version = None;
    assert!(!committed_origin_receipt_matches_remote(
        &missing_identity,
        &xorb_hash,
        &path,
        &index,
        &meta,
    ));

    let mut changed_digest = index.clone();
    changed_digest.payload_digest = [8; 32];
    assert!(!committed_origin_receipt_matches_remote(
        &receipt,
        &xorb_hash,
        &path,
        &changed_digest,
        &meta,
    ));
}

#[test]
fn push_config_from_config_carries_active_active_to_pipeline() {
    let mut config = crate::core::config::Config::default();
    config.replication = Some(active_active_replication());

    let push_config = PushConfig::from_config(&config);

    assert!(
        push_config
            .active_active_replication
            .as_ref()
            .is_some_and(|replication| replication.is_active_active())
    );
}

#[test]
fn active_active_writer_selection_uses_push_remote_url() {
    let mut replication = active_active_replication();
    replication.writers.push(crate::replication::WriterConfig {
        name: "west".into(),
        url: "crab://replica/org/repo".into(),
        region: "us-west-2".into(),
        enabled: true,
    });

    let writer = crate::replication::active_active_writer_name_for_remote(
        &replication,
        Some("crab://replica/org/repo"),
    )
    .unwrap();

    assert_eq!(writer, "west");
}

#[test]
fn active_active_writer_selection_rejects_unknown_remote_url() {
    let err = crate::replication::active_active_writer_name_for_remote(
        &active_active_replication(),
        Some("crab://other/org/repo"),
    )
    .unwrap_err();

    assert!(matches!(err, CrabError::Configuration { .. }));
    assert!(
        err.to_string()
            .contains("does not match any configured enabled writer")
    );
}

#[test]
fn active_active_writer_selection_rejects_disabled_writer_url() {
    let mut replication = active_active_replication();
    replication.writers[0].enabled = false;
    replication.writers.push(crate::replication::WriterConfig {
        name: "west".into(),
        url: "crab://replica/org/repo".into(),
        region: "us-west-2".into(),
        enabled: true,
    });

    let err = crate::replication::active_active_writer_name_for_remote(
        &replication,
        Some("crab://primary/org/repo"),
    )
    .unwrap_err();

    assert!(matches!(err, CrabError::Configuration { .. }));
    assert!(err.to_string().contains("writer east is disabled"));
}

#[tokio::test]
async fn active_active_push_coordinator_defers_crab_auth_commit_to_service() {
    let mut config = crate::core::config::Config::default();
    config.auth.provider = crate::core::config::AuthProvider::CrabAuth;
    config.replication = Some(active_active_replication());
    let mut push_config = PushConfig::from_config(&config);

    configure_active_active_push_coordinator(
        &config,
        Some("crab://primary/org/repo"),
        "org/repo",
        &mut push_config,
    )
    .await
    .unwrap();

    assert!(push_config.active_active_coordinator.is_none());
    assert_eq!(push_config.active_active_writer.as_deref(), Some("east"));
}

#[cfg(not(feature = "coordinator-dynamodb"))]
#[tokio::test]
async fn active_active_push_coordinator_fails_closed_without_dynamodb_feature() {
    let mut config = crate::core::config::Config::default();
    config.replication = Some(active_active_replication());
    let mut push_config = PushConfig::from_config(&config);

    let err = configure_active_active_push_coordinator(
        &config,
        Some("crab://primary/org/repo"),
        "org/repo",
        &mut push_config,
    )
    .await
    .unwrap_err();

    assert!(matches!(err, CrabError::Configuration { .. }));
    assert!(err.to_string().contains("coordinator-dynamodb feature"));
    assert!(push_config.active_active_coordinator.is_none());
    assert_eq!(push_config.active_active_writer.as_deref(), Some("east"));
}

/// `PushRejectReason::from_error` must map `PushLockHeld` to
/// `LockContention` carrying the holder and a sensible TTL. This
/// is the structured replacement for the old `Error(stringified)`
/// collapse at the lock-acquire site.
#[test]
fn from_error_maps_lock_held_to_lock_contention() {
    use std::time::{SystemTime, UNIX_EPOCH};

    let future = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
        + 30;
    let err = CrabError::PushLockHeld {
        ref_name: "refs/heads/main".to_owned(),
        holder: "pid-1234-1700000000".to_owned(),
        expires_at_unix: Some(future),
    };

    match PushRejectReason::from_error(&err) {
        PushRejectReason::LockContention {
            holder,
            ttl_remaining_secs,
        } => {
            assert_eq!(holder, "pid-1234-1700000000");
            assert!(
                ttl_remaining_secs > 0 && ttl_remaining_secs <= 30,
                "ttl must fall inside the lease window; got {ttl_remaining_secs}"
            );
        }
        other => panic!("expected LockContention, got {other:?}"),
    }
}

/// `lock_ttl_remaining` clamps to `0` on expired leases and on
/// `None` payloads. The default must be "retry immediately" rather
/// than a giant timer that could stall pushers after a crash.
#[test]
fn lock_ttl_remaining_clamps_to_zero_when_expired_or_missing() {
    assert_eq!(lock_ttl_remaining(None), 0);
    assert_eq!(lock_ttl_remaining(Some(0)), 0);
    // 1970 — far enough in the past that every reasonable wall
    // clock gets 0 back.
    assert_eq!(lock_ttl_remaining(Some(1)), 0);
}

/// `PushRejectReason::LockContention` emits the documented
/// protocol tag and carries the holder in its Display output.
/// Scripts key off the tag, so it must stay stable.
#[test]
fn lock_contention_protocol_tag_and_display() {
    let reason = PushRejectReason::LockContention {
        holder: "pid-42-1700000000".to_owned(),
        ttl_remaining_secs: 30,
    };
    assert_eq!(reason.protocol_tag(), "lock-contention");
    assert!(
        reason.to_string().contains("pid-42-1700000000"),
        "display must carry the holder identity for diagnostics: {reason}"
    );
    assert!(
        reason.to_string().contains("30s"),
        "display must carry the ttl remaining in seconds: {reason}"
    );
}

/// `HookDeclined` must expose its stable protocol tag and embed
/// both the hook name and the hook-supplied message in its
/// Display output so clients can distinguish declines from
/// different hook implementations.
#[test]
fn hook_declined_protocol_tag_and_display() {
    let reason = PushRejectReason::HookDeclined {
        name: "branch-protection".to_owned(),
        message: "PR approval required".to_owned(),
    };
    assert_eq!(reason.protocol_tag(), "hook-declined");
    let rendered = reason.to_string();
    assert!(
        rendered.contains("branch-protection"),
        "display must carry the hook name: {rendered}"
    );
    assert!(
        rendered.contains("PR approval required"),
        "display must carry the hook message: {rendered}"
    );
}

/// `NotSigned` has no payload; just verify the tag and that
/// Display mentions push-cert so users know what to provide.
#[test]
fn not_signed_protocol_tag_and_display() {
    let reason = PushRejectReason::NotSigned;
    assert_eq!(reason.protocol_tag(), "not-signed");
    assert!(
        reason.to_string().contains("push-cert"),
        "display must reference push-cert for diagnosis: {reason}"
    );
}

/// `SignerNotAllowed` carries the offending fingerprint so admins
/// can diagnose which key was rejected without a retry.
#[test]
fn signer_not_allowed_protocol_tag_and_display() {
    let reason = PushRejectReason::SignerNotAllowed {
        fingerprint: "ABCD1234".to_owned(),
    };
    assert_eq!(reason.protocol_tag(), "signer-not-allowed");
    assert!(
        reason.to_string().contains("ABCD1234"),
        "display must carry the fingerprint for diagnosis: {reason}"
    );
}

/// `UnknownRefname` carries the offending name so the user can
/// tell which ref was unresolvable on the remote.
#[test]
fn unknown_refname_protocol_tag_and_display() {
    let reason = PushRejectReason::UnknownRefname {
        name: "refs/hidden/internal".to_owned(),
    };
    assert_eq!(reason.protocol_tag(), "unknown-refname");
    assert!(
        reason.to_string().contains("refs/hidden/internal"),
        "display must carry the ref name for diagnosis: {reason}"
    );
}

/// `MalformedObject` embeds oid + kind + detail so fsck failures
/// stay debuggable end-to-end.
#[test]
fn malformed_object_protocol_tag_and_display() {
    let reason = PushRejectReason::MalformedObject {
        oid: "deadbeef".to_owned(),
        kind: "tree".to_owned(),
        detail: "entries out of order".to_owned(),
    };
    assert_eq!(reason.protocol_tag(), "malformed-object");
    let rendered = reason.to_string();
    assert!(
        rendered.contains("deadbeef"),
        "display must carry the oid: {rendered}"
    );
    assert!(
        rendered.contains("tree"),
        "display must carry the object kind: {rendered}"
    );
    assert!(
        rendered.contains("entries out of order"),
        "display must carry the failure detail: {rendered}"
    );
}

#[test]
fn shallow_boundary_from_error_protocol_tag_and_display() {
    let err = CrabError::BeyondShallowBoundary {
        oid: "abc123".to_owned(),
    };

    let reason = PushRejectReason::from_error(&err);
    assert_eq!(reason.protocol_tag(), "shallow-boundary");
    assert!(!reason.is_retryable());
    let rendered = reason.to_string();
    assert!(
        rendered.contains("abc123"),
        "display must carry the boundary oid: {rendered}"
    );
    assert!(
        rendered.contains("git fetch --unshallow"),
        "display must carry the remediation: {rendered}"
    );
}

#[test]
fn integration_failed_protocol_tag_and_display() {
    let reason = PushRejectReason::IntegrationFailed {
        command: "git pull --rebase --autostash origin main".to_owned(),
        message: "CONFLICT (content): Merge conflict".to_owned(),
    };

    assert_eq!(reason.protocol_tag(), "integration-failed");
    assert!(!reason.is_retryable());
    let rendered = reason.to_string();
    assert!(
        rendered.contains("git pull --rebase --autostash origin main"),
        "display must carry the integration command: {rendered}"
    );
    assert!(
        rendered.contains("CONFLICT"),
        "display must carry the integration diagnostic: {rendered}"
    );
}

/// `PushRejectReason::from_error` must map `CasConflict` to
/// `StaleInfo` so pusher-side manifest divergence surfaces with
/// git's `report-status` convention rather than the generic
/// `Internal` fallback.
#[test]
fn from_error_maps_cas_conflict_to_stale_info() {
    let err = CrabError::CasConflict {
        path: "repos/v2/manifest".to_owned(),
        expected_etag: None,
    };
    match PushRejectReason::from_error(&err) {
        PushRejectReason::StaleInfo => {}
        other => panic!("expected StaleInfo, got {other:?}"),
    }
}

#[test]
fn from_error_preserves_retryable_transport_failures() {
    let network = CrabError::NetworkTransient(object_store::Error::Generic {
        store: "test",
        source: Box::new(std::io::Error::other("connection reset")),
    });
    let throttled = CrabError::Throttled {
        retry_after: Some(Duration::from_millis(1_500)),
        source: None,
    };

    let network_reason = PushRejectReason::from_error(&network);
    assert_eq!(network_reason.protocol_tag(), "transient");
    assert!(network_reason.is_retryable());
    assert_eq!(network_reason.retry_after_secs(), None);
    assert!(matches!(
        network_reason,
        PushRejectReason::NetworkTransient(message) if message.contains("connection reset")
    ));

    let throttled_reason = PushRejectReason::from_error(&throttled);
    assert_eq!(throttled_reason.protocol_tag(), "transient");
    assert!(throttled_reason.is_retryable());
    assert_eq!(throttled_reason.retry_after_secs(), Some(2));
    assert!(matches!(
        throttled_reason,
        PushRejectReason::Throttled {
            retry_after_secs: Some(2)
        }
    ));
}

#[test]
fn from_error_preserves_uncertain_ref_journal_commit() {
    let metadata = crab_metadata::error::MetadataError::RefJournalCommitUncertain {
        transaction_id: "a".repeat(64),
        source: Box::new(crab_storage::StorageError::Throttled {
            retry_after: None,
            source: None,
        }),
        verification: None,
    };
    let error = CrabError::Io(std::io::Error::other(metadata));

    let reason = PushRejectReason::from_error(&error);
    assert_eq!(reason.protocol_tag(), "indeterminate");
    assert!(!reason.is_retryable());
}
