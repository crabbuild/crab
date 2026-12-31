use super::*;
use bytes::Bytes;
use sha1::{Digest, Sha1};
use std::collections::HashMap;
use std::process::Command;
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

use crate::git::remote_helper::FetchOptions;
use crab_metadata::commit_graph::{CommitEntry, CommitGraphSummary};
use crab_metadata::manifests::{PackEntry, PackList};

/// Build pack bytes with a valid trailing SHA1 checksum.
fn pack_with_sha1(content: &[u8]) -> Bytes {
    let mut hasher = Sha1::new();
    hasher.update(content);
    let hash = hasher.finalize();
    let mut buf = Vec::with_capacity(content.len() + crab_git::pack::PACK_SHA1_LEN);
    buf.extend_from_slice(content);
    buf.extend_from_slice(&hash);
    Bytes::from(buf)
}

/// In-memory pack store for testing.
struct TestPackStore {
    packs: Mutex<HashMap<String, Bytes>>,
}

impl TestPackStore {
    fn new(packs: Vec<(String, Bytes)>) -> Self {
        Self {
            packs: Mutex::new(packs.into_iter().collect()),
        }
    }
}

impl PackStore for TestPackStore {
    async fn list_remote_packs(&self) -> Result<Vec<PackInfo>> {
        let packs = self.packs.lock().unwrap();
        Ok(packs
            .iter()
            .map(|(id, data)| PackInfo {
                pack_id: id.clone(),
                size: data.len() as u64,
            })
            .collect())
    }

    async fn download_pack_to_path(&self, pack_id: &str, dest: &Path) -> Result<u64> {
        let bytes = {
            let packs = self.packs.lock().unwrap();
            packs
                .get(pack_id)
                .cloned()
                .ok_or_else(|| CrabError::NotFound {
                    path: pack_id.to_owned(),
                })?
        };
        tokio::fs::write(dest, &bytes).await?;
        Ok(bytes.len() as u64)
    }
}

struct MissingIndexPackStore {
    download_called: std::sync::atomic::AtomicBool,
}

impl PackStore for MissingIndexPackStore {
    async fn list_remote_packs(&self) -> Result<Vec<PackInfo>> {
        Ok(vec![PackInfo {
            pack_id: "missing-index".to_owned(),
            size: 1,
        }])
    }

    async fn download_pack_to_path(&self, _pack_id: &str, _dest: &Path) -> Result<u64> {
        self.download_called
            .store(true, std::sync::atomic::Ordering::SeqCst);
        Err(CrabError::Internal(
            "pack download must not start before index validation".to_owned(),
        ))
    }

    async fn validate_pack_index(&self, pack_id: &str) -> Result<Option<String>> {
        Err(CrabError::NotFound {
            path: format!("packs/pack-{pack_id}.idx"),
        })
    }
}

struct MismatchedIndexPackStore {
    inner: TestPackStore,
}

impl PackStore for MismatchedIndexPackStore {
    async fn list_remote_packs(&self) -> Result<Vec<PackInfo>> {
        self.inner.list_remote_packs().await
    }

    async fn download_pack_to_path(&self, pack_id: &str, dest: &Path) -> Result<u64> {
        self.inner.download_pack_to_path(pack_id, dest).await
    }

    async fn validate_pack_index(&self, _pack_id: &str) -> Result<Option<String>> {
        Ok(Some("0".repeat(40)))
    }
}

/// Store that fails the first N download attempts, then succeeds.
struct FailingPackStore {
    inner: TestPackStore,
    failures_remaining: Mutex<u32>,
}

impl FailingPackStore {
    fn new(packs: Vec<(String, Bytes)>, fail_count: u32) -> Self {
        Self {
            inner: TestPackStore::new(packs),
            failures_remaining: Mutex::new(fail_count),
        }
    }
}

impl PackStore for FailingPackStore {
    async fn list_remote_packs(&self) -> Result<Vec<PackInfo>> {
        self.inner.list_remote_packs().await
    }

    async fn download_pack_to_path(&self, pack_id: &str, dest: &Path) -> Result<u64> {
        {
            let mut remaining = self.failures_remaining.lock().unwrap();
            if *remaining > 0 {
                *remaining -= 1;
                return Err(CrabError::NetworkTransient(object_store::Error::Generic {
                    store: "test",
                    source: "injected failure".into(),
                }));
            }
        }
        self.inner.download_pack_to_path(pack_id, dest).await
    }
}

fn temp_git_dir() -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    let initialized = Command::new("git")
        .args(["init", "--bare"])
        .arg(directory.path())
        .output()
        .unwrap();
    assert!(initialized.status.success());
    directory
}

fn temp_repo_with_commit() -> (tempfile::TempDir, String, String) {
    let directory = tempfile::tempdir().unwrap();
    let initialized = Command::new("git")
        .arg("init")
        .arg(directory.path())
        .output()
        .unwrap();
    assert!(initialized.status.success());
    std::fs::write(directory.path().join("tracked.txt"), b"reachable content\n").unwrap();
    let added = Command::new("git")
        .arg("-C")
        .arg(directory.path())
        .args(["add", "tracked.txt"])
        .output()
        .unwrap();
    assert!(added.status.success());
    let committed = Command::new("git")
        .arg("-C")
        .arg(directory.path())
        .args([
            "-c",
            "user.name=Crab Test",
            "-c",
            "user.email=crab@example.invalid",
            "commit",
            "-m",
            "fixture",
        ])
        .output()
        .unwrap();
    assert!(committed.status.success());
    let commit = Command::new("git")
        .arg("-C")
        .arg(directory.path())
        .args(["rev-parse", "HEAD"])
        .output()
        .unwrap();
    assert!(commit.status.success());
    let blob = Command::new("git")
        .arg("-C")
        .arg(directory.path())
        .args(["rev-parse", "HEAD:tracked.txt"])
        .output()
        .unwrap();
    assert!(blob.status.success());
    (
        directory,
        String::from_utf8(commit.stdout).unwrap().trim().to_owned(),
        String::from_utf8(blob.stdout).unwrap().trim().to_owned(),
    )
}

fn real_git_pack() -> Bytes {
    pack_with_sha1(b"PACK\0\0\0\x02\0\0\0\0")
}

/// No-op graph provider for tests that don't need shallow support.
struct NoOpGraphProvider;

impl CommitGraphProvider for NoOpGraphProvider {
    async fn fetch_commit_graph(&self) -> Result<Option<Arc<dyn CommitGraphTraversal>>> {
        Ok(None)
    }

    async fn fetch_pack_list(&self) -> Result<PackList> {
        Ok(PackList::default())
    }
}

/// Graph provider with a pre-configured summary and pack list.
struct TestGraphProvider {
    summary: Option<CommitGraphSummary>,
    pack_list: PackList,
}

impl CommitGraphProvider for TestGraphProvider {
    async fn fetch_commit_graph(&self) -> Result<Option<Arc<dyn CommitGraphTraversal>>> {
        Ok(self
            .summary
            .clone()
            .map(|summary| Arc::new(summary) as Arc<dyn CommitGraphTraversal>))
    }

    async fn fetch_pack_list(&self) -> Result<PackList> {
        Ok(self.pack_list.clone())
    }
}

fn config_for(git_dir: &Path) -> FetchConfig {
    FetchConfig {
        download_concurrency: 4,
        max_retries: 3,
        git_dir: git_dir.to_owned(),
        ref_filtering: false,
        object_level_filtering: false,
        // Most existing tests never exercise the egress cap —
        // disable it so their pre-cap behavior is preserved.
        // Tests that *do* exercise the cap set it explicitly.
        max_egress_bytes: 0,
    }
}

async fn run_test_fetch_batch<S: PackStore + 'static, G: CommitGraphProvider>(
    entries: &[FetchEntry],
    config: &FetchConfig,
    store: Arc<S>,
    graph_provider: Option<&G>,
    fetch_options: &FetchOptions,
    cancel: &CancellationToken,
) -> Result<Vec<PathBuf>> {
    let manifest = Manifest::default_for_repo("refs/heads/main");
    run_fetch_batch(
        entries,
        &manifest,
        config,
        store,
        graph_provider,
        fetch_options,
        cancel,
    )
    .await
}

#[tokio::test]
async fn fetch_rejects_stale_manifest_proof_before_installation() {
    let tmp = temp_git_dir();
    let config = config_for(tmp.path());
    let store = Arc::new(TestPackStore::new(vec![(
        "unread".to_owned(),
        real_git_pack(),
    )]));
    let mut manifest = Manifest::default_for_repo("refs/heads/main");
    manifest.generation = 1;

    let error = run_fetch_batch(
        &[],
        &manifest,
        &config,
        store,
        None::<&NoOpGraphProvider>,
        &FetchOptions::default(),
        &CancellationToken::new(),
    )
    .await
    .expect_err("stale manifest proof must fail closed");

    assert!(matches!(error, CrabError::CorruptObject { .. }));
    assert_eq!(
        std::fs::read_dir(tmp.path().join("objects/pack"))
            .expect("read untouched pack directory")
            .count(),
        0
    );
}

#[tokio::test]
async fn fetch_rejects_partial_clone_filter_before_io() {
    let tmp = tempfile::tempdir().unwrap();
    let config = config_for(tmp.path());
    let store = Arc::new(TestPackStore::new(Vec::new()));
    let fetch_options = FetchOptions {
        depth: None,
        deepen_since: None,
        deepen_not: Vec::new(),
        deepen_relative: false,
        filter: Some(crate::git::remote_helper::FilterSpec::BlobNone),
    };

    let error = run_test_fetch_batch(
        &[],
        &config,
        store,
        None::<&NoOpGraphProvider>,
        &fetch_options,
        &CancellationToken::new(),
    )
    .await
    .expect_err("partial clone filters must fail before pack access");

    assert!(matches!(error, CrabError::Protocol(message) if message.contains("blob:none")));
    assert!(
        !tmp.path().join("objects/pack").exists(),
        "filter rejection must happen before creating the pack directory"
    );
}

#[tokio::test]
async fn fetch_rejects_missing_remote_index_before_pack_download() {
    let tmp = temp_git_dir();
    let mut config = config_for(tmp.path());
    config.max_retries = 0;
    let store = Arc::new(MissingIndexPackStore {
        download_called: std::sync::atomic::AtomicBool::new(false),
    });

    let error = run_test_fetch_batch(
        &[],
        &config,
        Arc::clone(&store),
        None::<&NoOpGraphProvider>,
        &FetchOptions::default(),
        &CancellationToken::new(),
    )
    .await
    .expect_err("missing remote index must reject fetch");

    assert!(matches!(error, CrabError::NotFound { path } if path.ends_with(".idx")));
    assert!(
        !store
            .download_called
            .load(std::sync::atomic::Ordering::SeqCst),
        "pack download must not start when its remote index is missing"
    );
    assert_eq!(
        std::fs::read_dir(tmp.path().join("objects/pack"))
            .expect("read pack directory")
            .count(),
        0
    );
}

#[tokio::test]
async fn fetch_rejects_index_for_different_pack_and_rolls_back() {
    let tmp = temp_git_dir();
    let config = config_for(tmp.path());
    let pack_id = "d".repeat(64);
    let store = Arc::new(MismatchedIndexPackStore {
        inner: TestPackStore::new(vec![(pack_id.clone(), real_git_pack())]),
    });

    let error = run_test_fetch_batch(
        &[],
        &config,
        store,
        None::<&NoOpGraphProvider>,
        &FetchOptions::default(),
        &CancellationToken::new(),
    )
    .await
    .expect_err("index checksum for another pack must fail fetch");

    assert!(matches!(error, CrabError::PackIntegrity { .. }));
    let pack_dir = tmp.path().join("objects/pack");
    assert!(!pack_dir.join(pack_filename(&pack_id)).exists());
    assert!(!pack_dir.join(idx_filename(&pack_id)).exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn fetch_install_lock_serializes_acquirers() {
    let pack_dir = tempfile::tempdir().unwrap();
    let first = acquire_fetch_install_lock(pack_dir.path()).await.unwrap();
    let second_dir = pack_dir.path().to_owned();

    let second_task =
        tokio::spawn(async move { acquire_fetch_install_lock(&second_dir).await.unwrap() });

    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    assert!(
        !second_task.is_finished(),
        "second lock should wait for the first guard to drop"
    );

    drop(first);
    let second = tokio::time::timeout(std::time::Duration::from_secs(1), second_task)
        .await
        .expect("second lock should acquire after first guard drops")
        .unwrap();
    drop(second);
}

// --- SHA1 verification ---

#[test]
fn valid_pack_passes_sha1_verification() {
    let pack = pack_with_sha1(b"PACK valid content here");
    assert!(verify_pack_sha1(&pack).is_ok());
}

#[test]
fn corrupted_pack_fails_sha1_verification() {
    let mut pack = pack_with_sha1(b"PACK valid content here").to_vec();
    // Flip a bit in the content region.
    pack[4] ^= 0x01;
    assert!(matches!(
        verify_pack_sha1(&pack),
        Err(CrabError::PackIntegrity { .. })
    ));
}

#[test]
fn truncated_pack_fails_sha1_verification() {
    // Fewer than 20 bytes — can't even hold a SHA1 trailer.
    let short = b"too short";
    assert!(matches!(
        verify_pack_sha1(short),
        Err(CrabError::PackIntegrity { .. })
    ));
}

// --- Successful fetch writes pack to correct location ---

#[tokio::test]
async fn fetch_writes_pack_to_pack_dir() {
    let tmp = temp_git_dir();
    let git_dir = tmp.path();
    let config = config_for(git_dir);

    let pack_data = real_git_pack();
    let store = Arc::new(TestPackStore::new(vec![(
        "abc123".to_owned(),
        pack_data.clone(),
    )]));

    let installed = run_test_fetch_batch(
        &[],
        &config,
        store,
        None::<&NoOpGraphProvider>,
        &FetchOptions::default(),
        &CancellationToken::new(),
    )
    .await
    .unwrap();

    assert_eq!(installed.len(), 1);
    let expected = git_dir.join("objects/pack/pack-abc123.pack");
    assert_eq!(installed[0], expected);
    assert!(expected.exists());

    let on_disk = std::fs::read(&expected).unwrap();
    assert_eq!(on_disk, &pack_data[..]);
}

#[tokio::test]
async fn fetch_rejects_download_size_mismatch_before_installation() {
    let tmp = temp_git_dir();
    let pack_dir = tmp.path().join("objects/pack");
    let pack_data = real_git_pack();
    let store = TestPackStore::new(vec![("size-mismatch".to_owned(), pack_data.clone())]);
    let pack_info = PackInfo {
        pack_id: "size-mismatch".to_owned(),
        size: pack_data.len() as u64 + 1,
    };
    let final_path = pack_dir.join(pack_filename(&pack_info.pack_id));

    let error = download_and_install(
        &pack_info,
        &store,
        &pack_dir,
        &final_path,
        &Semaphore::new(1),
    )
    .await
    .unwrap_err();

    assert!(matches!(error, CrabError::CorruptObject { .. }));
    assert!(error.to_string().contains("manifest advertises"));
    assert!(!final_path.exists());
    assert_eq!(std::fs::read_dir(&pack_dir).unwrap().count(), 0);
}

#[tokio::test]
async fn batch_validation_rejects_missing_ref_tip_and_rolls_back() {
    let tmp = temp_git_dir();
    let config = config_for(tmp.path());
    let pack_id = "b".repeat(64);
    let store = Arc::new(TestPackStore::new(vec![(pack_id.clone(), real_git_pack())]));
    let missing_tip = "a".repeat(40);
    let entries = [FetchEntry {
        sha: missing_tip.clone(),
        ref_name: "refs/heads/main".to_owned(),
    }];

    let error = run_test_fetch_batch(
        &entries,
        &config,
        store,
        None::<&NoOpGraphProvider>,
        &FetchOptions::default(),
        &CancellationToken::new(),
    )
    .await
    .expect_err("an advertised ref tip must exist after fetch");

    assert!(matches!(
        error,
        CrabError::FetchMalformedObject { oid, kind, .. }
            if oid == missing_tip && kind == "ref-tip"
    ));
    let pack_dir = tmp.path().join("objects/pack");
    assert!(!pack_dir.join(pack_filename(&pack_id)).exists());
    assert!(!pack_dir.join(idx_filename(&pack_id)).exists());
    assert!(!pack_dir.join(format!("pack-{pack_id}.rev")).exists());
}

#[tokio::test]
async fn rejected_unshallow_preserves_existing_boundary() {
    let tmp = temp_git_dir();
    let config = config_for(tmp.path());
    let original_boundary = "2222222222222222222222222222222222222222\n";
    std::fs::write(tmp.path().join("shallow"), original_boundary).unwrap();
    let pack_id = "c".repeat(64);
    let pack_data = real_git_pack();
    let store = Arc::new(TestPackStore::new(vec![(
        pack_id.clone(),
        pack_data.clone(),
    )]));
    let missing_tip = "1111111111111111111111111111111111111111".to_owned();
    let graph = TestGraphProvider {
        summary: Some(CommitGraphSummary {
            generation: 1,
            commits: vec![CommitEntry {
                oid: missing_tip.clone(),
                gen_number: 0,
                parents: Vec::new(),
            }],
        }),
        pack_list: PackList {
            generation: 1,
            entries: vec![PackEntry::new(&pack_id, pack_data.len() as u64, Vec::new())],
        },
    };
    let entries = [FetchEntry {
        sha: missing_tip,
        ref_name: "refs/heads/main".to_owned(),
    }];

    run_test_fetch_batch(
        &entries,
        &config,
        store,
        Some(&graph),
        &FetchOptions {
            depth: Some(u32::MAX),
            deepen_since: None,
            deepen_not: Vec::new(),
            deepen_relative: false,
            filter: None,
        },
        &CancellationToken::new(),
    )
    .await
    .expect_err("missing advertised tip must reject the prepared unshallow fetch");

    assert_eq!(
        std::fs::read_to_string(tmp.path().join("shallow")).unwrap(),
        original_boundary
    );
}

// --- Tempfile is cleaned up on error ---

#[tokio::test]
async fn tempfile_cleaned_up_on_persistent_error() {
    let tmp = temp_git_dir();
    let git_dir = tmp.path();
    let config = FetchConfig {
        download_concurrency: 4,
        max_retries: 0,
        git_dir: git_dir.to_owned(),
        ref_filtering: false,
        object_level_filtering: false,
        max_egress_bytes: 0,
    };

    let store = Arc::new(FailingPackStore::new(
        vec![("bad-pack".to_owned(), pack_with_sha1(b"data"))],
        100,
    ));

    let result = run_test_fetch_batch(
        &[],
        &config,
        store,
        None::<&NoOpGraphProvider>,
        &FetchOptions::default(),
        &CancellationToken::new(),
    )
    .await;
    assert!(result.is_err());

    // No files should remain in the pack directory (tempfile cleaned up).
    let pack_dir = git_dir.join("objects/pack");
    if pack_dir.exists() {
        let entries: Vec<_> = std::fs::read_dir(&pack_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .collect();
        assert!(
            entries.is_empty(),
            "expected no files in pack dir, found: {entries:?}"
        );
    }
}

// --- Atomic rename ensures no partial packs ---

#[tokio::test]
async fn no_partial_pack_on_success() {
    let tmp = temp_git_dir();
    let git_dir = tmp.path();
    let config = config_for(git_dir);

    let pack_data = real_git_pack();
    let store = Arc::new(TestPackStore::new(vec![(
        "def456".to_owned(),
        pack_data.clone(),
    )]));

    let installed = run_test_fetch_batch(
        &[],
        &config,
        store,
        None::<&NoOpGraphProvider>,
        &FetchOptions::default(),
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(installed.len(), 1);

    // Only canonical final artifacts should exist — no temp files.
    let pack_dir = git_dir.join("objects/pack");
    let entries: Vec<_> = std::fs::read_dir(&pack_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .collect();
    let mut names = entries
        .iter()
        .map(|entry| entry.file_name())
        .collect::<Vec<_>>();
    names.sort();
    assert_eq!(
        names,
        ["pack-def456.idx", "pack-def456.pack", "pack-def456.rev",].map(std::ffi::OsString::from)
    );
}

#[tokio::test]
async fn successful_indexed_fetch_removes_download_tempfile() {
    let tmp = temp_git_dir();
    let git_dir = tmp.path();
    let config = config_for(git_dir);
    let store = Arc::new(TestPackStore::new(vec![(
        "indexed".to_owned(),
        real_git_pack(),
    )]));

    run_test_fetch_batch(
        &[],
        &config,
        store,
        None::<&NoOpGraphProvider>,
        &FetchOptions::default(),
        &CancellationToken::new(),
    )
    .await
    .unwrap();

    let pack_dir = git_dir.join("objects/pack");
    let mut entries: Vec<_> = std::fs::read_dir(pack_dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    entries.sort();
    assert_eq!(
        entries,
        ["pack-indexed.idx", "pack-indexed.pack", "pack-indexed.rev",]
            .map(std::ffi::OsString::from)
    );
}

// --- Retry succeeds after transient failure ---

#[tokio::test]
async fn retry_succeeds_after_transient_failure() {
    let tmp = temp_git_dir();
    let git_dir = tmp.path();
    let config = config_for(git_dir);

    let pack_data = real_git_pack();
    let store = Arc::new(FailingPackStore::new(
        vec![("retry-pack".to_owned(), pack_data.clone())],
        2,
    ));

    let installed = run_test_fetch_batch(
        &[],
        &config,
        store,
        None::<&NoOpGraphProvider>,
        &FetchOptions::default(),
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(installed.len(), 1);

    let expected = git_dir.join("objects/pack/pack-retry-pack.pack");
    assert!(expected.exists());
    let on_disk = std::fs::read(&expected).unwrap();
    assert_eq!(on_disk, &pack_data[..]);
}

// --- Already-present packs are skipped ---

#[tokio::test]
async fn already_present_packs_are_skipped() {
    let tmp = temp_git_dir();
    let git_dir = tmp.path();
    let config = config_for(git_dir);

    let pack_dir = git_dir.join("objects/pack");
    std::fs::create_dir_all(&pack_dir).unwrap();
    std::fs::write(pack_dir.join("pack-existing.pack"), b"already here").unwrap();
    std::fs::write(pack_dir.join("pack-existing.idx"), b"index").unwrap();

    let store = Arc::new(TestPackStore::new(vec![(
        "existing".to_owned(),
        pack_with_sha1(b"remote data"),
    )]));

    let installed = run_test_fetch_batch(
        &[],
        &config,
        store,
        None::<&NoOpGraphProvider>,
        &FetchOptions::default(),
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    assert!(installed.is_empty(), "should skip already-present pack");

    let on_disk = std::fs::read(pack_dir.join("pack-existing.pack")).unwrap();
    assert_eq!(on_disk, b"already here");
}

#[tokio::test]
async fn pack_without_idx_is_fetched_again() {
    let tmp = temp_git_dir();
    let git_dir = tmp.path();
    let config = config_for(git_dir);

    let pack_dir = git_dir.join("objects/pack");
    std::fs::create_dir_all(&pack_dir).unwrap();
    std::fs::write(pack_dir.join("pack-existing.pack"), b"pack without index").unwrap();

    let remote_pack = real_git_pack();
    let store = Arc::new(TestPackStore::new(vec![(
        "existing".to_owned(),
        remote_pack.clone(),
    )]));

    let installed = run_test_fetch_batch(
        &[],
        &config,
        store,
        None::<&NoOpGraphProvider>,
        &FetchOptions::default(),
        &CancellationToken::new(),
    )
    .await
    .unwrap();

    assert_eq!(installed.len(), 1, "pack-only install should be repaired");
    let on_disk = std::fs::read(pack_dir.join("pack-existing.pack")).unwrap();
    assert_eq!(on_disk, &remote_pack[..]);
}

// --- Multiple packs fetched ---

#[tokio::test]
async fn fetches_multiple_packs() {
    let tmp = temp_git_dir();
    let git_dir = tmp.path();
    let config = config_for(git_dir);

    let store = Arc::new(TestPackStore::new(vec![
        ("pack-a".to_owned(), real_git_pack()),
        ("pack-b".to_owned(), real_git_pack()),
    ]));

    let installed = run_test_fetch_batch(
        &[],
        &config,
        store,
        None::<&NoOpGraphProvider>,
        &FetchOptions::default(),
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(installed.len(), 2);

    let pack_dir = git_dir.join("objects/pack");
    assert!(pack_dir.join("pack-pack-a.pack").exists());
    assert!(pack_dir.join("pack-pack-b.pack").exists());
}

// --- Opportunistic shard sync removed ---
//
// The `ShardSyncer` trait, `spawn_opportunistic_shard_sync`, and
// `NoOpSyncer` have been deleted. `ShardSynchronizer` (the concrete
// type in `metadata/shard_sync.rs`) is now invoked directly from
// clone/pull/fetch in section 10 of the SlateDB metadata spec.

// --- Auth error propagation ---

/// Store that returns an auth error on download.
struct AuthFailingStore {
    inner: TestPackStore,
    error: Mutex<Option<CrabError>>,
}

impl AuthFailingStore {
    fn permission_denied(packs: Vec<(String, Bytes)>) -> Self {
        Self {
            inner: TestPackStore::new(packs),
            error: Mutex::new(Some(CrabError::Storage(
                object_store::Error::PermissionDenied {
                    path: "repo/packs/test".into(),
                    source: "403 Forbidden".into(),
                },
            ))),
        }
    }

    fn unauthenticated(packs: Vec<(String, Bytes)>) -> Self {
        Self {
            inner: TestPackStore::new(packs),
            error: Mutex::new(Some(CrabError::Storage(
                object_store::Error::Unauthenticated {
                    path: "repo/packs/test".into(),
                    source: "401 Unauthorized".into(),
                },
            ))),
        }
    }

    fn expired_token(packs: Vec<(String, Bytes)>) -> Self {
        Self {
            inner: TestPackStore::new(packs),
            error: Mutex::new(Some(CrabError::Storage(object_store::Error::Generic {
                store: "S3",
                source: "The security token included in the request is expired".into(),
            }))),
        }
    }
}

impl PackStore for AuthFailingStore {
    async fn list_remote_packs(&self) -> Result<Vec<PackInfo>> {
        self.inner.list_remote_packs().await
    }

    async fn download_pack_to_path(&self, pack_id: &str, dest: &Path) -> Result<u64> {
        let err = {
            let mut guard = self.error.lock().unwrap();
            guard.take()
        };
        match err {
            Some(e) => Err(e),
            None => self.inner.download_pack_to_path(pack_id, dest).await,
        }
    }
}

#[tokio::test]
async fn auth_failed_propagated_with_correct_error_code() {
    let tmp = temp_git_dir();
    let config = config_for(tmp.path());

    let store = Arc::new(AuthFailingStore::permission_denied(vec![(
        "auth-pack".to_owned(),
        pack_with_sha1(b"PACK data"),
    )]));

    let result = run_test_fetch_batch(
        &[],
        &config,
        store,
        None::<&NoOpGraphProvider>,
        &FetchOptions::default(),
        &CancellationToken::new(),
    )
    .await;
    assert!(
        matches!(result, Err(CrabError::AuthFailed { .. })),
        "expected AuthFailed, got {result:?}"
    );
    let err_msg = result.unwrap_err().to_string();
    assert!(
        err_msg.contains("CRAB-E0042"),
        "error message should contain CRAB-E0042: {err_msg}"
    );
}

#[tokio::test]
async fn no_credentials_propagated_with_correct_error_code() {
    let tmp = temp_git_dir();
    let config = config_for(tmp.path());

    let store = Arc::new(AuthFailingStore::unauthenticated(vec![(
        "auth-pack".to_owned(),
        pack_with_sha1(b"PACK data"),
    )]));

    let result = run_test_fetch_batch(
        &[],
        &config,
        store,
        None::<&NoOpGraphProvider>,
        &FetchOptions::default(),
        &CancellationToken::new(),
    )
    .await;
    assert!(
        matches!(result, Err(CrabError::NoCredentials)),
        "expected NoCredentials, got {result:?}"
    );
    let err_msg = result.unwrap_err().to_string();
    assert!(
        err_msg.contains("CRAB-E0040"),
        "error message should contain CRAB-E0040: {err_msg}"
    );
}

#[tokio::test]
async fn expired_token_propagated_with_correct_error_code() {
    let tmp = temp_git_dir();
    let config = config_for(tmp.path());

    let store = Arc::new(AuthFailingStore::expired_token(vec![(
        "auth-pack".to_owned(),
        pack_with_sha1(b"PACK data"),
    )]));

    let result = run_test_fetch_batch(
        &[],
        &config,
        store,
        None::<&NoOpGraphProvider>,
        &FetchOptions::default(),
        &CancellationToken::new(),
    )
    .await;
    assert!(
        matches!(result, Err(CrabError::AuthExpired { .. })),
        "expected AuthExpired, got {result:?}"
    );
    let err_msg = result.unwrap_err().to_string();
    assert!(
        err_msg.contains("CRAB-E0043"),
        "error message should contain CRAB-E0043: {err_msg}"
    );
}

#[tokio::test]
async fn auth_errors_are_not_retried() {
    let tmp = temp_git_dir();
    let config = FetchConfig {
        download_concurrency: 4,
        max_retries: 5,
        git_dir: tmp.path().to_owned(),
        ref_filtering: false,
        object_level_filtering: false,
        max_egress_bytes: 0,
    };

    // The store only has one error to give. If the fetch pipeline
    // retried, the second attempt would succeed — so a failure here
    // proves the auth error was propagated immediately.
    let store = Arc::new(AuthFailingStore::permission_denied(vec![(
        "retry-auth".to_owned(),
        pack_with_sha1(b"PACK data"),
    )]));

    let result = run_test_fetch_batch(
        &[],
        &config,
        store,
        None::<&NoOpGraphProvider>,
        &FetchOptions::default(),
        &CancellationToken::new(),
    )
    .await;
    assert!(
        matches!(result, Err(CrabError::AuthFailed { .. })),
        "auth error should propagate immediately without retry, got {result:?}"
    );
}

// --- Shallow fetch ---

fn linear_chain(len: usize) -> (CommitGraphSummary, String) {
    let mut commits = Vec::with_capacity(len);
    for i in 0..len {
        let parents = if i == 0 {
            vec![]
        } else {
            vec![format!("c{}", i - 1)]
        };
        commits.push(CommitEntry {
            oid: format!("c{i}"),
            gen_number: i as u64,
            parents,
        });
    }
    let tip = format!("c{}", len - 1);
    (
        CommitGraphSummary {
            generation: 1,
            commits,
        },
        tip,
    )
}

#[tokio::test]
async fn shallow_fetch_writes_shallow_file() {
    let tmp = temp_git_dir();
    let git_dir = tmp.path();
    let config = config_for(git_dir);

    let pack_data = real_git_pack();
    let store = Arc::new(TestPackStore::new(vec![(
        "shallow-pack".to_owned(),
        pack_data.clone(),
    )]));

    let (summary, tip) = linear_chain(5);
    let graph = TestGraphProvider {
        summary: Some(summary),
        pack_list: PackList {
            generation: 1,
            entries: vec![PackEntry::new(
                "shallow-pack",
                pack_data.len() as u64,
                Vec::new(),
            )],
        },
    };

    let entries = vec![FetchEntry {
        sha: tip,
        ref_name: "refs/heads/main".into(),
    }];

    let installed = run_shallow_fetch(
        &entries,
        &config,
        store,
        Some(&graph),
        2,
        false,
        &CancellationToken::new(),
    )
    .await
    .unwrap();

    assert_eq!(installed.installed.len(), 1);
    apply_shallow_update(git_dir, &installed.shallow_update)
        .await
        .unwrap();

    // .git/shallow should exist with boundary commits.
    let shallow_path = git_dir.join("shallow");
    assert!(shallow_path.exists(), ".git/shallow should be written");
    let content = std::fs::read_to_string(&shallow_path).unwrap();
    assert!(!content.is_empty(), "shallow file should have content");
}

#[tokio::test]
async fn relative_deepen_advances_existing_shallow_boundary() {
    let tmp = temp_git_dir();
    let git_dir = tmp.path();
    let config = config_for(git_dir);
    shallow::write_shallow_file(git_dir, &["c4"]).await.unwrap();

    let pack_data = real_git_pack();
    let store = Arc::new(TestPackStore::new(vec![(
        "relative-pack".to_owned(),
        pack_data.clone(),
    )]));
    let (summary, tip) = linear_chain(5);
    let graph = TestGraphProvider {
        summary: Some(summary),
        pack_list: PackList {
            generation: 1,
            entries: vec![PackEntry::new(
                "relative-pack",
                pack_data.len() as u64,
                Vec::new(),
            )],
        },
    };
    let entries = vec![FetchEntry {
        sha: tip,
        ref_name: "refs/heads/main".to_owned(),
    }];

    let prepared = run_shallow_fetch(
        &entries,
        &config,
        store,
        Some(&graph),
        1,
        true,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    apply_shallow_update(git_dir, &prepared.shallow_update)
        .await
        .unwrap();

    assert_eq!(shallow::read_shallow_file(git_dir).await.unwrap(), ["c3"]);
}

#[tokio::test]
async fn relative_deepen_past_compacted_edge_falls_back_to_full_fetch() {
    let tmp = temp_git_dir();
    let git_dir = tmp.path();
    let config = config_for(git_dir);
    shallow::write_shallow_file(git_dir, &["c1"]).await.unwrap();

    let pack_data = real_git_pack();
    let store = Arc::new(TestPackStore::new(vec![(
        "compacted-pack".to_owned(),
        pack_data.clone(),
    )]));
    let (mut summary, tip) = linear_chain(5);
    summary.compact_to_limit(4);
    let graph = TestGraphProvider {
        summary: Some(summary),
        pack_list: PackList::default(),
    };
    let entries = vec![FetchEntry {
        sha: tip,
        ref_name: "refs/heads/main".to_owned(),
    }];

    let installed = run_shallow_fetch(
        &entries,
        &config,
        store,
        Some(&graph),
        1,
        true,
        &CancellationToken::new(),
    )
    .await
    .unwrap();

    assert_eq!(installed.installed.len(), 1);
    apply_shallow_update(git_dir, &installed.shallow_update)
        .await
        .unwrap();
    assert!(!git_dir.join("shallow").exists());
}

#[tokio::test]
async fn shallow_fetch_without_graph_falls_back_to_full() {
    let tmp = temp_git_dir();
    let git_dir = tmp.path();
    let config = config_for(git_dir);

    let pack_data = real_git_pack();
    let store = Arc::new(TestPackStore::new(vec![(
        "fb-pack".to_owned(),
        pack_data.clone(),
    )]));

    // Graph provider returns None — no summary on remote.
    let graph = TestGraphProvider {
        summary: None,
        pack_list: PackList::default(),
    };

    let fetch_opts = FetchOptions {
        depth: Some(3),
        deepen_since: None,
        deepen_not: Vec::new(),
        deepen_relative: false,
        filter: None,
    };

    let installed = run_test_fetch_batch(
        &[],
        &config,
        store,
        Some(&graph),
        &fetch_opts,
        &CancellationToken::new(),
    )
    .await
    .unwrap();

    // Falls back to full fetch — pack is downloaded.
    assert_eq!(installed.len(), 1);

    // No shallow file should be written (full fetch fallback).
    assert!(!git_dir.join("shallow").exists());
}

#[tokio::test]
async fn unshallow_removes_shallow_file() {
    let tmp = temp_git_dir();
    let git_dir = tmp.path();
    let config = config_for(git_dir);

    // Pre-create a .git/shallow file to simulate an existing shallow clone.
    std::fs::write(git_dir.join("shallow"), b"c3\n").unwrap();

    let pack_data = real_git_pack();
    let store = Arc::new(TestPackStore::new(vec![(
        "us-pack".to_owned(),
        pack_data.clone(),
    )]));

    let fetch_opts = FetchOptions {
        depth: Some(0),
        deepen_since: None,
        deepen_not: Vec::new(),
        deepen_relative: false,
        filter: None,
    };

    let installed = run_test_fetch_batch(
        &[],
        &config,
        store,
        None::<&NoOpGraphProvider>,
        &fetch_opts,
        &CancellationToken::new(),
    )
    .await
    .unwrap();

    assert_eq!(installed.len(), 1);
    // .git/shallow should be removed.
    assert!(
        !git_dir.join("shallow").exists(),
        ".git/shallow should be removed after unshallow"
    );
}

#[tokio::test]
async fn depth_zero_without_shallow_file_is_normal_fetch() {
    let tmp = temp_git_dir();
    let git_dir = tmp.path();
    let config = config_for(git_dir);

    let pack_data = real_git_pack();
    let store = Arc::new(TestPackStore::new(vec![(
        "norm-pack".to_owned(),
        pack_data.clone(),
    )]));

    // depth=0 but no .git/shallow file — not an unshallow, just normal.
    let fetch_opts = FetchOptions {
        depth: Some(0),
        deepen_since: None,
        deepen_not: Vec::new(),
        deepen_relative: false,
        filter: None,
    };

    let installed = run_test_fetch_batch(
        &[],
        &config,
        store,
        None::<&NoOpGraphProvider>,
        &fetch_opts,
        &CancellationToken::new(),
    )
    .await
    .unwrap();

    assert_eq!(installed.len(), 1);
}

// --- Boundary check ---

#[test]
fn check_shallow_boundary_reachable_oid() {
    let reachable: HashSet<String> = ["c4", "c3"].iter().map(|s| s.to_string()).collect();
    assert!(check_shallow_boundary("c4", &reachable).is_ok());
}

#[test]
fn check_shallow_boundary_unreachable_oid() {
    let reachable: HashSet<String> = ["c4", "c3"].iter().map(|s| s.to_string()).collect();
    let result = check_shallow_boundary("c1", &reachable);
    assert!(
        matches!(result, Err(CrabError::BeyondShallowBoundary { .. })),
        "expected BeyondShallowBoundary, got {result:?}"
    );
}

#[test]
fn beyond_shallow_boundary_error_message() {
    let err = CrabError::BeyondShallowBoundary {
        oid: "abc123".into(),
    };
    let msg = err.to_string();
    assert!(msg.contains("abc123"));
    assert!(msg.contains("CRAB-E0091"));
    assert!(msg.contains("--deepen"));
    assert!(msg.contains("--unshallow"));
}

// --- Ref-based pack filtering ---

#[test]
fn fetch_config_ref_filtering_defaults_to_false() {
    let config = FetchConfig::default();
    assert!(!config.ref_filtering);
}

#[tokio::test]
async fn ref_tip_intersection_never_omits_unproven_packs() {
    let tmp = temp_git_dir();
    let git_dir = tmp.path();
    let mut config = config_for(git_dir);
    config.ref_filtering = true;

    let relevant_data = real_git_pack();
    let irrelevant_data = real_git_pack();

    let store = Arc::new(TestPackStore::new(vec![
        ("relevant-pack".to_owned(), relevant_data.clone()),
        ("irrelevant-pack".to_owned(), irrelevant_data.clone()),
    ]));

    let graph = TestGraphProvider {
        summary: Some(CommitGraphSummary {
            generation: 1,
            commits: vec![
                CommitEntry {
                    oid: "sha_main".to_owned(),
                    gen_number: 0,
                    parents: Vec::new(),
                },
                CommitEntry {
                    oid: "sha_other_branch".to_owned(),
                    gen_number: 0,
                    parents: Vec::new(),
                },
            ],
        }),
        pack_list: PackList {
            generation: 1,
            entries: vec![
                PackEntry::new(
                    "relevant-pack",
                    relevant_data.len() as u64,
                    vec!["sha_main".to_string()],
                ),
                PackEntry::new(
                    "irrelevant-pack",
                    irrelevant_data.len() as u64,
                    vec!["sha_other_branch".to_string()],
                ),
            ],
        },
    };

    let entries = vec![FetchEntry {
        sha: "sha_main".to_string(),
        ref_name: "refs/heads/main".into(),
    }];

    let installed = run_full_fetch(
        &entries,
        &config,
        store,
        Some(&graph),
        &CancellationToken::new(),
    )
    .await
    .unwrap();

    assert_eq!(installed.len(), 2);
    let pack_dir = git_dir.join("objects/pack");
    assert!(pack_dir.join("pack-relevant-pack.pack").exists());
    assert!(
        pack_dir.join("pack-irrelevant-pack.pack").exists(),
        "requested-ref intersection is not exact local-object proof"
    );
}

#[tokio::test]
async fn ref_filtering_keeps_ancestor_packs_for_descendant_tip() {
    let tmp = temp_git_dir();
    let git_dir = tmp.path();
    let mut config = config_for(git_dir);
    config.ref_filtering = true;

    let base_data = real_git_pack();
    let child_data = real_git_pack();

    let store = Arc::new(TestPackStore::new(vec![
        ("base-pack".to_owned(), base_data.clone()),
        ("child-pack".to_owned(), child_data.clone()),
    ]));

    let graph = TestGraphProvider {
        summary: Some(CommitGraphSummary {
            generation: 1,
            commits: vec![
                CommitEntry {
                    oid: "sha_base".to_owned(),
                    gen_number: 0,
                    parents: Vec::new(),
                },
                CommitEntry {
                    oid: "sha_child".to_owned(),
                    gen_number: 1,
                    parents: vec!["sha_base".to_owned()],
                },
            ],
        }),
        pack_list: PackList {
            generation: 1,
            entries: vec![
                PackEntry::new(
                    "base-pack",
                    base_data.len() as u64,
                    vec!["sha_base".to_owned()],
                ),
                PackEntry::new(
                    "child-pack",
                    child_data.len() as u64,
                    vec!["sha_child".to_owned()],
                ),
            ],
        },
    };

    let entries = vec![FetchEntry {
        sha: "sha_child".to_owned(),
        ref_name: "refs/heads/main".into(),
    }];

    let installed = run_full_fetch(
        &entries,
        &config,
        store,
        Some(&graph),
        &CancellationToken::new(),
    )
    .await
    .unwrap();

    assert_eq!(installed.len(), 2);
    let pack_dir = git_dir.join("objects/pack");
    assert!(pack_dir.join("pack-base-pack.pack").exists());
    assert!(pack_dir.join("pack-child-pack.pack").exists());
}

#[tokio::test]
async fn ref_filtering_keeps_packs_without_filtering_proof() {
    let tmp = temp_git_dir();
    let git_dir = tmp.path();
    let mut config = config_for(git_dir);
    config.ref_filtering = true;

    let legacy_data = real_git_pack();
    let tagged_data = real_git_pack();

    let store = Arc::new(TestPackStore::new(vec![
        ("legacy-pack".to_owned(), legacy_data.clone()),
        ("tagged-pack".to_owned(), tagged_data.clone()),
    ]));

    let graph = TestGraphProvider {
        summary: Some(CommitGraphSummary {
            generation: 1,
            commits: vec![
                CommitEntry {
                    oid: "sha_main".to_owned(),
                    gen_number: 0,
                    parents: Vec::new(),
                },
                CommitEntry {
                    oid: "sha_other".to_owned(),
                    gen_number: 0,
                    parents: Vec::new(),
                },
            ],
        }),
        pack_list: PackList {
            generation: 1,
            entries: vec![
                // Empty tips carry no filtering proof.
                PackEntry::new("legacy-pack", legacy_data.len() as u64, Vec::new()),
                // Tagged pack with non-matching ref tips.
                PackEntry::new(
                    "tagged-pack",
                    tagged_data.len() as u64,
                    vec!["sha_other".to_string()],
                ),
            ],
        },
    };

    let entries = vec![FetchEntry {
        sha: "sha_main".to_string(),
        ref_name: "refs/heads/main".into(),
    }];

    let installed = run_full_fetch(
        &entries,
        &config,
        store,
        Some(&graph),
        &CancellationToken::new(),
    )
    .await
    .unwrap();

    assert_eq!(installed.len(), 2);
    let pack_dir = git_dir.join("objects/pack");
    assert!(
        pack_dir.join("pack-legacy-pack.pack").exists(),
        "pack without a filtering proof should always be downloaded"
    );
    assert!(
        pack_dir.join("pack-tagged-pack.pack").exists(),
        "a non-local recorded tip must remain conservative"
    );
}

#[tokio::test]
async fn ref_filtering_disabled_downloads_all_packs() {
    let tmp = temp_git_dir();
    let git_dir = tmp.path();
    let config = config_for(git_dir);
    // ref_filtering is false by default in config_for.
    assert!(!config.ref_filtering);

    let pack_a = real_git_pack();
    let pack_b = real_git_pack();

    let store = Arc::new(TestPackStore::new(vec![
        ("pack-a".to_owned(), pack_a.clone()),
        ("pack-b".to_owned(), pack_b.clone()),
    ]));

    let graph = TestGraphProvider {
        summary: None,
        pack_list: PackList {
            generation: 1,
            entries: vec![
                PackEntry::new("pack-a", pack_a.len() as u64, vec!["sha_main".to_string()]),
                PackEntry::new("pack-b", pack_b.len() as u64, vec!["sha_other".to_string()]),
            ],
        },
    };

    let entries = vec![FetchEntry {
        sha: "sha_main".to_string(),
        ref_name: "refs/heads/main".into(),
    }];

    let installed = run_full_fetch(
        &entries,
        &config,
        store,
        Some(&graph),
        &CancellationToken::new(),
    )
    .await
    .unwrap();

    // Both packs downloaded when filtering is disabled.
    assert_eq!(installed.len(), 2);
}

#[tokio::test]
async fn ref_filtering_without_graph_provider_downloads_all() {
    let tmp = temp_git_dir();
    let git_dir = tmp.path();
    let mut config = config_for(git_dir);
    config.ref_filtering = true;

    let pack_data = real_git_pack();
    let store = Arc::new(TestPackStore::new(vec![(
        "ng-pack".to_owned(),
        pack_data.clone(),
    )]));

    let entries = vec![FetchEntry {
        sha: "sha_main".to_string(),
        ref_name: "refs/heads/main".into(),
    }];

    // No graph provider — filtering cannot run, falls back to full fetch.
    let installed = run_full_fetch(
        &entries,
        &config,
        store,
        None::<&NoOpGraphProvider>,
        &CancellationToken::new(),
    )
    .await
    .unwrap();

    assert_eq!(installed.len(), 1);
}

#[tokio::test]
async fn local_object_closure_omits_only_exactly_complete_packs() {
    let (repo, tip, _) = temp_repo_with_commit();
    let remote = vec![
        PackInfo {
            pack_id: "complete".to_owned(),
            size: 100,
        },
        PackInfo {
            pack_id: "legacy".to_owned(),
            size: 200,
        },
    ];
    let pack_list = PackList {
        generation: 1,
        entries: vec![
            PackEntry::new("complete", 100, vec![tip]),
            PackEntry::new("legacy", 200, Vec::new()),
        ],
    };

    let selected =
        filter_packs_by_local_object_closure(&remote, &pack_list, &repo.path().join(".git"))
            .await
            .unwrap();

    assert_eq!(selected, vec![remote[1].clone()]);
}

#[tokio::test]
async fn local_object_closure_keeps_pack_when_reachable_blob_is_missing() {
    let (repo, tip, blob) = temp_repo_with_commit();
    let loose_blob = repo
        .path()
        .join(".git/objects")
        .join(&blob[..2])
        .join(&blob[2..]);
    std::fs::remove_file(loose_blob).unwrap();
    let remote = vec![PackInfo {
        pack_id: "incomplete".to_owned(),
        size: 100,
    }];
    let pack_list = PackList {
        generation: 1,
        entries: vec![PackEntry::new("incomplete", 100, vec![tip])],
    };

    let selected =
        filter_packs_by_local_object_closure(&remote, &pack_list, &repo.path().join(".git"))
            .await
            .unwrap();

    assert_eq!(selected, remote);
}

// --- Object-level filtering ---

#[test]
fn fetch_config_object_level_filtering_defaults_to_false() {
    let config = FetchConfig::default();
    assert!(!config.object_level_filtering);
}

#[tokio::test]
async fn object_level_filtering_enabled_fetch_succeeds() {
    let tmp = temp_git_dir();
    let git_dir = tmp.path();
    let mut config = config_for(git_dir);
    config.object_level_filtering = true;

    let pack_data = real_git_pack();
    let store = Arc::new(TestPackStore::new(vec![("olf-pack".to_owned(), pack_data)]));

    let installed = run_test_fetch_batch(
        &[],
        &config,
        store,
        None::<&NoOpGraphProvider>,
        &FetchOptions::default(),
        &CancellationToken::new(),
    )
    .await
    .unwrap();

    assert_eq!(installed.len(), 1);
    let pack_dir = git_dir.join("objects/pack");
    assert!(pack_dir.join("pack-olf-pack.pack").exists());
}

// --- Egress size cap (uploadpack.maxEgressBytes) ---

/// Serialize installs (`download_concurrency = 1`) so the egress
/// check observes packs in deterministic order. The cap semantics
/// we assert are insensitive to ordering, but serializing makes
/// "only N of M packs installed" checks reliable.
fn serialized_egress_config(git_dir: &Path, max_egress_bytes: u64) -> FetchConfig {
    FetchConfig {
        download_concurrency: 1,
        max_retries: 0,
        git_dir: git_dir.to_owned(),
        ref_filtering: false,
        object_level_filtering: false,
        max_egress_bytes,
    }
}

#[tokio::test]
async fn fetch_exceeding_max_egress_cancels_cleanly() {
    let tmp = temp_git_dir();
    let git_dir = tmp.path();
    let pack_a = real_git_pack();
    let pack_b = real_git_pack();
    let pack_c = real_git_pack();
    let planned = (pack_a.len() + pack_b.len() + pack_c.len()) as u64;
    let cap = planned - 1;
    let config = serialized_egress_config(git_dir, cap);

    let store = Arc::new(TestPackStore::new(vec![
        ("egress-a".to_owned(), pack_a),
        ("egress-b".to_owned(), pack_b),
        ("egress-c".to_owned(), pack_c),
    ]));

    let result = run_test_fetch_batch(
        &[],
        &config,
        store,
        None::<&NoOpGraphProvider>,
        &FetchOptions::default(),
        &CancellationToken::new(),
    )
    .await;

    match result {
        Err(CrabError::FetchTooLarge { size, limit }) => {
            assert!(size > cap, "running total {size} must exceed cap {cap}");
            assert_eq!(limit, cap);
        }
        other => panic!("expected FetchTooLarge, got {other:?}"),
    }

    let pack_dir = git_dir.join("objects/pack");
    let on_disk: Vec<_> = std::fs::read_dir(&pack_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .collect();
    assert!(
        on_disk.is_empty(),
        "preflight egress rejection should avoid installing packs"
    );
}

#[tokio::test]
async fn fetch_at_limit_succeeds() {
    let tmp = temp_git_dir();
    let git_dir = tmp.path();
    let pack_a = real_git_pack();
    let pack_b = real_git_pack();
    let cap = (pack_a.len() + pack_b.len()) as u64;
    let config = serialized_egress_config(git_dir, cap);

    let store = Arc::new(TestPackStore::new(vec![
        ("at-limit-a".to_owned(), pack_a),
        ("at-limit-b".to_owned(), pack_b),
    ]));

    let installed = run_test_fetch_batch(
        &[],
        &config,
        store,
        None::<&NoOpGraphProvider>,
        &FetchOptions::default(),
        &CancellationToken::new(),
    )
    .await
    .expect("fetch exactly at the cap should succeed");

    assert_eq!(installed.len(), 2);
    let pack_dir = git_dir.join("objects/pack");
    assert!(pack_dir.join("pack-at-limit-a.pack").exists());
    assert!(pack_dir.join("pack-at-limit-b.pack").exists());
}

#[tokio::test]
async fn fetch_max_egress_zero_means_unlimited() {
    let tmp = temp_git_dir();
    let git_dir = tmp.path();
    let config = serialized_egress_config(git_dir, 0);

    let mut packs = Vec::new();
    for i in 0..10 {
        packs.push((format!("unlim-{i}"), real_git_pack()));
    }
    let store = Arc::new(TestPackStore::new(packs));

    let installed = run_test_fetch_batch(
        &[],
        &config,
        store,
        None::<&NoOpGraphProvider>,
        &FetchOptions::default(),
        &CancellationToken::new(),
    )
    .await
    .expect("max_egress_bytes = 0 should disable the check entirely");

    assert_eq!(installed.len(), 10);
}
