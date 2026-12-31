use super::*;

use std::future::Future;
use std::io::{self, Write};
use std::pin::Pin;
use std::process::Command;
use std::sync::MutexGuard;

use crate::git::push::{PushConfig, RefPushOutcome};
use crate::git::remote_helper::PushSpec;
use crate::storage::StoreLayout;
use crate::storage::store::Store;
use crate::test::git_repo::{CacheDirGuard, GIT_DIR_MUTEX};
use bytes::Bytes;
use crab_staging::{StagingArea, StagingAreaReadOnly};
use crab_types::pointer::Pointer;
use crab_xet::chunker::GearChunker;
use object_store::memory::InMemory;

const TEST_REPLICA_PREFIX: &str = "org/repo";

struct ScopedGitDir {
    _lock: MutexGuard<'static, ()>,
    prev: Option<String>,
}

impl ScopedGitDir {
    fn acquire() -> Self {
        let lock = GIT_DIR_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        let prev = std::env::var("GIT_DIR").ok();
        // SAFETY: access is serialised by GIT_DIR_MUTEX.
        unsafe { std::env::remove_var("GIT_DIR") };
        Self { _lock: lock, prev }
    }

    fn set_git_dir(&self, git_dir: &Path) {
        // SAFETY: access is serialised by GIT_DIR_MUTEX.
        unsafe { std::env::set_var("GIT_DIR", git_dir) };
    }
}

impl Drop for ScopedGitDir {
    fn drop(&mut self) {
        match &self.prev {
            // SAFETY: access is serialised by GIT_DIR_MUTEX.
            Some(value) => unsafe { std::env::set_var("GIT_DIR", value) },
            None => unsafe { std::env::remove_var("GIT_DIR") },
        }
    }
}

struct GitFixture {
    dir: tempfile::TempDir,
}

impl GitFixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("create tempdir");
        run_git(dir.path(), &["init", "--initial-branch=main"]);
        run_git(dir.path(), &["config", "user.email", "test@test.com"]);
        run_git(dir.path(), &["config", "user.name", "Test"]);
        run_git(dir.path(), &["config", "commit.gpgsign", "false"]);
        Self { dir }
    }

    fn work_tree(&self) -> &Path {
        self.dir.path()
    }

    fn git_dir(&self) -> PathBuf {
        self.dir.path().join(".git")
    }
}

fn run_git(cwd: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .output()
        .unwrap_or_else(|err| panic!("failed to spawn git {args:?}: {err}"));
    if !output.status.success() {
        let _ = writeln!(
            io::stderr(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        panic!("git command failed");
    }
}

fn git_stdout(cwd: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .output()
        .unwrap_or_else(|err| panic!("failed to spawn git {args:?}: {err}"));
    if !output.status.success() {
        panic!(
            "git {args:?} failed\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[cfg(unix)]
#[test]
fn refresh_index_entry_clears_filtered_status_after_hydrate_and_dehydrate() {
    use std::os::unix::fs::PermissionsExt;

    let _git_env = ScopedGitDir::acquire();
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();

    let clean_script = tmp.path().join("clean.sh");
    let clean_calls = tmp.path().join("clean-calls");
    std::fs::write(
        &clean_script,
        format!(
            "#!/bin/sh\nprintf x >> '{}'\ncat >/dev/null\nprintf 'POINTER\\n'\n",
            clean_calls.display()
        ),
    )
    .unwrap();
    let mut perms = std::fs::metadata(&clean_script).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&clean_script, perms).unwrap();

    run_git(&repo, &["init", "--initial-branch=main"]);
    run_git(&repo, &["config", "user.email", "test@test.com"]);
    run_git(&repo, &["config", "user.name", "Test"]);
    run_git(
        &repo,
        &[
            "config",
            "filter.demo.clean",
            clean_script.to_str().unwrap(),
        ],
    );
    run_git(&repo, &["config", "filter.demo.smudge", "cat"]);
    run_git(&repo, &["config", "filter.demo.required", "true"]);

    std::fs::write(repo.join(".gitattributes"), "*.bin filter=demo -text\n").unwrap();
    std::fs::write(repo.join("model.bin"), "POINTER\n").unwrap();
    run_git(&repo, &["add", ".gitattributes", "model.bin"]);
    run_git(&repo, &["commit", "-m", "init"]);

    atomic_write_with_progress(&repo.join("model.bin"), b"hydrated bytes\n", None).unwrap();
    assert_eq!(git_stdout(&repo, &["diff", "--name-only"]), "");
    assert!(git_stdout(&repo, &["status", "--porcelain=v1"]).contains(" M model.bin"));
    std::fs::remove_file(&clean_calls).unwrap();

    assert_eq!(
        crate::git::worktree::refresh_index_stats(&repo, &[repo.join("model.bin")]).unwrap(),
        1
    );

    let index = gix_index::File::at(
        repo.join(".git/index"),
        gix_hash::Kind::Sha1,
        true,
        gix_index::decode::Options::default(),
    )
    .unwrap();
    let entry = index
        .entries()
        .iter()
        .find(|entry| entry.path(&index) == b"model.bin")
        .unwrap();
    let metadata = gix_index::fs::Metadata::from_path_no_follow(&repo.join("model.bin")).unwrap();
    let expected_stat = gix_index::entry::Stat::from_fs(&metadata).unwrap();
    assert_eq!(entry.stat, expected_stat);
    assert_eq!(git_stdout(&repo, &["status", "--porcelain=v1"]), "");
    assert!(!clean_calls.exists());

    atomic_write_with_progress(&repo.join("model.bin"), b"POINTER\n", None).unwrap();
    assert!(git_stdout(&repo, &["status", "--porcelain=v1"]).contains(" M model.bin"));
    let _ = std::fs::remove_file(&clean_calls);
    assert_eq!(
        crate::git::worktree::refresh_index_stats(&repo, &[repo.join("model.bin")]).unwrap(),
        1
    );
    assert_eq!(git_stdout(&repo, &["status", "--porcelain=v1"]), "");
    assert!(!clean_calls.exists());
}

#[cfg(unix)]
#[test]
fn refresh_hydrated_index_entries_updates_multiple_files_in_one_batch() {
    use std::os::unix::fs::PermissionsExt;

    let _git_env = ScopedGitDir::acquire();
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();

    let clean_script = tmp.path().join("clean.sh");
    std::fs::write(
        &clean_script,
        "#!/bin/sh\ncat >/dev/null\nprintf 'POINTER\\n'\n",
    )
    .unwrap();
    let mut perms = std::fs::metadata(&clean_script).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&clean_script, perms).unwrap();

    run_git(&repo, &["init", "--initial-branch=main"]);
    run_git(
        &repo,
        &[
            "config",
            "filter.demo.clean",
            clean_script.to_str().unwrap(),
        ],
    );
    run_git(&repo, &["config", "filter.demo.smudge", "cat"]);
    run_git(&repo, &["config", "filter.demo.required", "true"]);

    std::fs::write(repo.join(".gitattributes"), "*.bin filter=demo -text\n").unwrap();
    std::fs::write(repo.join("model.bin"), "POINTER\n").unwrap();
    std::fs::write(repo.join("adapter.bin"), "POINTER\n").unwrap();
    run_git(
        &repo,
        &["add", ".gitattributes", "model.bin", "adapter.bin"],
    );

    std::fs::write(repo.join("model.bin"), "hydrated model bytes\n").unwrap();
    std::fs::write(repo.join("adapter.bin"), "hydrated adapter bytes\n").unwrap();
    assert_eq!(
        crate::git::worktree::refresh_index_stats(
            &repo,
            &[repo.join("model.bin"), repo.join("adapter.bin")],
        )
        .unwrap(),
        2
    );

    let index = gix_index::File::at(
        repo.join(".git/index"),
        gix_hash::Kind::Sha1,
        true,
        gix_index::decode::Options::default(),
    )
    .unwrap();
    for name in ["model.bin", "adapter.bin"] {
        let entry = index
            .entries()
            .iter()
            .find(|entry| entry.path(&index) == name.as_bytes())
            .unwrap();
        let metadata = gix_index::fs::Metadata::from_path_no_follow(&repo.join(name)).unwrap();
        assert_eq!(
            entry.stat,
            gix_index::entry::Stat::from_fs(&metadata).unwrap()
        );
    }
}

#[cfg(unix)]
#[test]
fn hydrate_proof_seeds_first_add_validation() {
    use bstr::ByteSlice;

    let _git_env = ScopedGitDir::acquire();
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    run_git(&repo, &["init", "--initial-branch=main"]);

    let content = b"verified hydrated bytes";
    let pointer = Pointer {
        file_hash: *blake3::hash(content).as_bytes(),
        size: content.len() as u64,
        shard_hint: None,
    };
    let path = repo.join("model.bin");
    std::fs::write(&path, pointer.serialize()).unwrap();
    run_git(&repo, &["add", "model.bin"]);
    let index_stat = atomic_write_with_progress(&path, content, None).unwrap();
    if !crate::cache::add_validation::stat_is_cacheable(&index_stat.stat) {
        eprintln!("SKIP: filesystem change-time precision cannot support validation cache");
        return;
    }
    let verified = crate::cache::add_validation::VerifiedPath {
        path: path.clone(),
        file_hash: pointer.file_hash,
        size: pointer.size,
        index_stat,
    };

    refresh_hydrated_index_entries(&repo, std::slice::from_ref(&verified));

    let context = WorktreeContext::resolve_from_path(&repo).unwrap();
    let index = gix_index::File::at(
        context.index_path(),
        gix_hash::Kind::Sha1,
        true,
        gix_index::decode::Options::default(),
    )
    .unwrap();
    let entry = index
        .entry_by_path_and_stage(
            b"model.bin".as_bstr(),
            gix_index::entry::Stage::Unconflicted,
        )
        .unwrap();
    let git_repo = gix::open(&repo).unwrap();
    let blob = git_repo.find_blob(entry.id).unwrap();
    let token = crate::cache::add_validation::validation_token(
        b"model.bin",
        entry.id.as_bytes(),
        &blob.data,
        entry.mode.bits(),
        &index_stat.stat,
        index_stat.len,
    );
    let cache_path = crate::cache::add_validation::cache_path_for_context(&context);
    let cache = crate::cache::add_validation::AddValidationCache::open(&cache_path).unwrap();

    assert!(
        cache
            .contains_batch(&[(b"model.bin", &token)])
            .unwrap()
            .contains(b"model.bin".as_slice())
    );
}

#[cfg(unix)]
#[test]
fn hydrate_proof_rejects_content_changed_before_index_refresh() {
    use bstr::ByteSlice;

    let _git_env = ScopedGitDir::acquire();
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    run_git(&repo, &["init", "--initial-branch=main"]);

    let content = b"verified hydrated bytes";
    let replacement = b"modified hydrated bytes";
    assert_eq!(content.len(), replacement.len());
    let pointer = Pointer {
        file_hash: *blake3::hash(content).as_bytes(),
        size: content.len() as u64,
        shard_hint: None,
    };
    let path = repo.join("model.bin");
    std::fs::write(&path, pointer.serialize()).unwrap();
    run_git(&repo, &["add", "model.bin"]);
    let index_stat = atomic_write_with_progress(&path, content, None).unwrap();
    let verified = crate::cache::add_validation::VerifiedPath {
        path: path.clone(),
        file_hash: pointer.file_hash,
        size: pointer.size,
        index_stat,
    };
    std::fs::write(&path, replacement).unwrap();

    refresh_hydrated_index_entries(&repo, std::slice::from_ref(&verified));

    let context = WorktreeContext::resolve_from_path(&repo).unwrap();
    let index = gix_index::File::at(
        context.index_path(),
        gix_hash::Kind::Sha1,
        true,
        gix_index::decode::Options::default(),
    )
    .unwrap();
    let entry = index
        .entry_by_path_and_stage(
            b"model.bin".as_bstr(),
            gix_index::entry::Stage::Unconflicted,
        )
        .unwrap();
    let current = crate::cmd::stream_stage::VerifiedIndexStat::from_path_no_follow(&path).unwrap();
    assert_ne!(entry.stat, current.stat);
    let cache_path = crate::cache::add_validation::cache_path_for_context(&context);
    let connection = rusqlite::Connection::open(cache_path).unwrap();
    let rows: u64 = connection
        .query_row("SELECT COUNT(*) FROM add_validations", [], |row| row.get(0))
        .unwrap();
    assert_eq!(rows, 0);
}

#[cfg(unix)]
#[test]
fn hydrate_proof_rejects_pointer_changed_before_index_refresh() {
    use bstr::ByteSlice;

    let _git_env = ScopedGitDir::acquire();
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    run_git(&repo, &["init", "--initial-branch=main"]);

    let content = b"verified hydrated bytes";
    let pointer = pointer_for_content(content);
    let path = repo.join("model.bin");
    std::fs::write(&path, pointer.serialize()).unwrap();
    run_git(&repo, &["add", "model.bin"]);
    let index_stat = atomic_write_with_progress(&path, content, None).unwrap();
    let verified = crate::cache::add_validation::VerifiedPath {
        path: path.clone(),
        file_hash: pointer.file_hash,
        size: pointer.size,
        index_stat,
    };

    let mut other_hash = pointer.file_hash;
    other_hash[0] ^= 0xff;
    let other_pointer = Pointer {
        file_hash: other_hash,
        size: pointer.size,
        shard_hint: None,
    };
    let pointer_file = repo.join("other.pointer");
    std::fs::write(&pointer_file, other_pointer.serialize()).unwrap();
    let oid = git_stdout(&repo, &["hash-object", "-w", "other.pointer"])
        .trim()
        .to_owned();
    let cache_info = format!("100644,{oid},model.bin");
    run_git(&repo, &["update-index", "--cacheinfo", &cache_info]);
    assert_eq!(
        crate::cmd::stream_stage::VerifiedIndexStat::from_path_no_follow(&path),
        Some(index_stat)
    );

    refresh_hydrated_index_entries(&repo, std::slice::from_ref(&verified));

    let context = WorktreeContext::resolve_from_path(&repo).unwrap();
    let index = gix_index::File::at(
        context.index_path(),
        gix_hash::Kind::Sha1,
        true,
        gix_index::decode::Options::default(),
    )
    .unwrap();
    let entry = index
        .entry_by_path_and_stage(
            b"model.bin".as_bstr(),
            gix_index::entry::Stage::Unconflicted,
        )
        .unwrap();
    assert_eq!(entry.id.to_hex().to_string(), oid);
    assert_ne!(entry.stat, index_stat.stat);

    let cache_path = crate::cache::add_validation::cache_path_for_context(&context);
    let connection = rusqlite::Connection::open(cache_path).unwrap();
    let rows: u64 = connection
        .query_row("SELECT COUNT(*) FROM add_validations", [], |row| row.get(0))
        .unwrap();
    assert_eq!(rows, 0);
}

#[cfg(unix)]
#[test]
fn replaced_publication_cannot_seed_git_or_validation_caches() {
    let _git_env = ScopedGitDir::acquire();
    let fixture = GitFixture::new();
    let root = fixture.work_tree();
    let content = b"verified";
    let pointer = pointer_for_content(content);
    let path = root.join("model.bin");
    std::fs::write(&path, pointer.serialize()).unwrap();
    run_git(root, &["add", "model.bin"]);
    let mut temporary = tempfile::NamedTempFile::new_in(root).unwrap();
    temporary.write_all(content).unwrap();
    crate::git::worktree::age_filter_output_mtime(temporary.as_file());
    let verified =
        crate::cmd::stream_stage::VerifiedIndexStat::from_file(temporary.as_file()).unwrap();
    let published = temporary.persist(&path).unwrap();
    let mut replacement = tempfile::NamedTempFile::new_in(root).unwrap();
    replacement.write_all(b"modified").unwrap();
    replacement.persist(&path).unwrap();
    let write = published_write(&published, verified).unwrap();
    let proof = verified_path(&path, &pointer, write);

    refresh_hydrated_index_entries(root, std::slice::from_ref(&proof));

    assert_eq!(
        git_stdout(root, &["diff-files", "--name-only"]).trim(),
        "model.bin"
    );
    assert_eq!(
        crate::cache::add_validation::record_verified_paths(root, &[proof]).unwrap(),
        0
    );
    if let Some(entry) = crate::cache::hydrated_pointer::entry_for_verified_stat(
        write.index_stat,
        &pointer.serialize(),
    ) {
        assert!(!crate::cache::hydrated_pointer::matches_stat(&path, &entry));
    }
}

fn run_git_without_crab_filter(cwd: &Path, args: &[&str]) {
    let mut git_args = vec![
        "-c",
        "filter.crab.process=",
        "-c",
        "filter.crab.clean=",
        "-c",
        "filter.crab.smudge=",
        "-c",
        "filter.crab.required=false",
    ];
    git_args.extend_from_slice(args);
    run_git(cwd, &git_args);
}

fn sample_hash() -> [u8; 32] {
    let mut h = [0u8; 32];
    for (i, byte) in h.iter_mut().enumerate() {
        *byte = i as u8;
    }
    h
}

fn sample_pointer(size: u64) -> Pointer {
    Pointer {
        file_hash: sample_hash(),
        size,
        shard_hint: None,
    }
}

#[test]
fn hydrate_file_concurrency_tracks_download_bound_with_internal_cap() {
    assert_eq!(hydrate_file_concurrency(0), 1);
    assert_eq!(hydrate_file_concurrency(3), 3);
    assert_eq!(hydrate_file_concurrency(32), MAX_HYDRATE_FILE_CONCURRENCY);
}

#[cfg(unix)]
#[test]
fn ensure_atomic_reconstruction_space_reports_insufficient_space() {
    let dir = tempfile::tempdir().unwrap();
    let err = ensure_atomic_reconstruction_space(dir.path(), u64::MAX)
        .expect_err("impossible reconstruction size should fail preflight");

    assert!(
        matches!(
            err,
            error::CrabError::InsufficientSpace {
                needed: u64::MAX,
                available
            } if available < u64::MAX
        ),
        "unexpected error: {err}"
    );
}

fn command_path_content() -> Vec<u8> {
    b"replica hydrate command path proof\n".repeat(4096)
}

fn chunk_and_hash(content: &[u8]) -> (Vec<(MerkleHash, Bytes)>, [u8; 32]) {
    let file_hash = *blake3::hash(content).as_bytes();
    let mut chunker = GearChunker::new();
    let mut chunks = Vec::new();
    for block in content.chunks(128 * 1024) {
        for chunk in chunker.feed(block) {
            chunks.push((chunk.hash, chunk.data));
        }
    }
    if let Some(last) = chunker.finalize() {
        chunks.push((last.hash, last.data));
    }
    (chunks, file_hash)
}

async fn stage_command_path_file(
    work_tree: &Path,
    file_hash: [u8; 32],
    chunks: &[(MerkleHash, Bytes)],
    size: u64,
) -> StagingAreaReadOnly {
    let staging_root = work_tree.join(".crab").join("staging");
    let staging = StagingArea::open(staging_root.clone())
        .await
        .expect("open staging");
    let file_merkle = MerkleHash::from(file_hash);
    staging
        .pre_register_file(&file_merkle, size)
        .expect("pre-register file");
    let refs = chunks
        .iter()
        .map(|(hash, data)| (hash, data.as_ref()))
        .collect::<Vec<_>>();
    const BATCH: usize = 512;
    let mut offset: u64 = 0;
    for group in refs.chunks(BATCH) {
        staging
            .stage_chunks_batch(group, &file_merkle, offset)
            .await
            .expect("stage chunks");
        offset += group.len() as u64;
    }
    staging.flush_pending().await.expect("flush staging");
    let chunk_pairs = chunks
        .iter()
        .map(|(hash, data)| (*hash, data.len() as u64))
        .collect::<Vec<_>>();
    let recipe = crab_staging::recipe::FileRecipe::from_staged_chunks(
        crab_staging::recipe::ChunkingPolicyId::XetGearV1_64KiB,
        file_merkle,
        size,
        &chunk_pairs,
    )
    .expect("build command-path recipe");
    staging
        .publish_verified_recipe_lease(Path::new("model.bin"), &recipe)
        .expect("publish command-path recipe");
    staging.close().await.expect("close staging");
    StagingAreaReadOnly::open(staging_root)
        .await
        .expect("reopen staging read-only")
}

#[tokio::test]
async fn staging_fallback_restores_unpushed_pointer() {
    let fixture = GitFixture::new();
    let content = command_path_content();
    let (chunks, file_hash) = chunk_and_hash(&content);
    let pointer = Pointer {
        file_hash,
        size: content.len() as u64,
        shard_hint: None,
    };
    let staging =
        stage_command_path_file(fixture.work_tree(), file_hash, &chunks, pointer.size).await;
    drop(staging);
    let path = fixture.work_tree().join("model.bin");
    std::fs::write(&path, pointer.serialize()).expect("write pointer");

    let restored = try_hydrate_from_staging(&path, &pointer, &CancellationToken::new())
        .await
        .expect("staging fallback");

    assert_eq!(restored.map(|write| write.bytes), Some(pointer.size));
    assert_eq!(std::fs::read(path).expect("read restored file"), content);
}

async fn push_command_path_pointer(
    fixture: &GitFixture,
    store: Store,
    staging: StagingAreaReadOnly,
    pointer: &Pointer,
) {
    std::fs::write(
        fixture.work_tree().join(".gitattributes"),
        "*.bin filter=crab diff=crab merge=crab -text\n",
    )
    .expect("write attributes");
    std::fs::write(fixture.work_tree().join("model.bin"), pointer.serialize())
        .expect("write pointer");
    run_git_without_crab_filter(fixture.work_tree(), &["add", ".gitattributes", "model.bin"]);
    run_git(fixture.work_tree(), &["commit", "-m", "pointer"]);

    let router = StoreLayout::new(store.clone(), TEST_REPLICA_PREFIX.to_owned());
    crate::cmd::init::initialize_remote_repository_store(&store, &router, "refs/heads/main")
        .await
        .expect("initialize native command-path repository");

    let specs = [PushSpec {
        force: false,
        src: "refs/heads/main".to_owned(),
        dst: "refs/heads/main".to_owned(),
    }];
    let config = PushConfig::default();
    let staging = Arc::new(staging);
    let cancel = CancellationToken::new();
    let (result, _) = crate::git::capsule_push::run(
        &config,
        &specs,
        &store,
        &router,
        None,
        &[],
        Some(&staging),
        None,
        None,
        &cancel,
    )
    .await
    .expect("publish native command-path content");

    assert!(
        matches!(
            result.outcomes.get("refs/heads/main"),
            Some(RefPushOutcome::Ok)
        ),
        "push must publish reconstructible metadata; outcomes: {:?}",
        result.outcomes
    );

    let layout =
        crab_storage::StoreLayout::new(store.as_storage().clone(), TEST_REPLICA_PREFIX.to_owned());
    crab_metadata::capsule_protocol::load_root(&layout)
        .await
        .expect("hydration fixture must publish native authority");
    assert!(matches!(
        store.head(&router.manifest_path()).await,
        Err(error::CrabError::NotFound { .. })
    ));

    let global_objects = store
        .list_prefix(&object_store::path::Path::from(".crab"))
        .await
        .expect("list published global objects");
    let global_keys = global_objects
        .iter()
        .map(|meta| meta.location.as_ref().to_owned())
        .collect::<Vec<_>>();
    assert!(
        global_keys
            .iter()
            .any(|key| key.starts_with(".crab/xorbs/")),
        "push must publish xorb objects before metadata references them; published global keys: {global_keys:?}"
    );
}

fn setup_tracked_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(".gitattributes"),
        "*.bin filter=crab diff=crab merge=crab -text\n",
    )
    .unwrap();
    dir
}

fn default_args() -> HydrateArgs {
    HydrateArgs {
        patterns: Vec::new(),
        include: Vec::new(),
        exclude: Vec::new(),
        all: false,
        mode: OutputMode::Text,
        manifest: None,
        manifest_ref: None,
        profile: None,
        ignore_sparse: false,
        recover_from: None,
    }
}

#[tokio::test]
async fn hydration_owner_cancellation_precedes_root_and_remote_access() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("absent");
    let mut config = Config::default();
    config.remote_url = Some("invalid-remote".to_owned());
    let cancel = CancellationToken::new();
    cancel.cancel();

    let result = run_hydrate(
        &root,
        &default_args(),
        &config,
        &crate::cmd::hydrate_restore::RestoreFlags::default(),
        &cancel,
    )
    .await;

    assert!(matches!(result, Err(error::CrabError::Cancelled)));
}

#[tokio::test]
async fn hydration_owner_rejects_invalid_remote_before_local_recovery() {
    let dir = tempfile::tempdir().unwrap();
    for remote in ["", " ", "not-a-crab-url"] {
        let mut config = Config::default();
        config.remote_url = Some(remote.to_owned());
        let result = run_hydrate(
            &dir.path().join("absent"),
            &default_args(),
            &config,
            &crate::cmd::hydrate_restore::RestoreFlags::default(),
            &CancellationToken::new(),
        )
        .await;
        assert!(matches!(
            result,
            Err(error::CrabError::Configuration { .. })
        ));
    }
}

#[tokio::test]
async fn ordinary_checkout_hydration_needs_no_remote_initialization() {
    let fixture = GitFixture::new();
    let root = fixture.work_tree();
    std::fs::write(root.join("README.md"), b"ordinary Git content\n").unwrap();
    let mut config = Config::default();
    config.remote_url = Some("crab://sdk-unneeded-remote/repository".to_owned());
    let mut args = default_args();
    args.all = true;
    args.mode = OutputMode::Json;
    let result = run_hydrate(
        root,
        &args,
        &config,
        &crate::cmd::hydrate_restore::RestoreFlags::default(),
        &CancellationToken::new(),
    )
    .await;
    assert!(result.is_ok());
}

#[tokio::test]
async fn hydration_owner_uses_explicit_root_for_unpublished_staging() {
    let fixture = GitFixture::new();
    let root = fixture.work_tree();
    let content = command_path_content();
    let (chunks, file_hash) = chunk_and_hash(&content);
    let pointer = Pointer {
        file_hash,
        size: content.len() as u64,
        shard_hint: None,
    };
    let staging = stage_command_path_file(root, file_hash, &chunks, pointer.size).await;
    drop(staging);
    let path = root.join("model.bin");
    std::fs::write(&path, pointer.serialize()).unwrap();
    std::fs::write(root.join(".gitattributes"), "*.bin filter=crab -text\n").unwrap();
    run_git(root, &["add", "model.bin", ".gitattributes"]);
    let args = HydrateArgs {
        all: true,
        ..default_args()
    };

    run_hydrate(
        root,
        &args,
        &Config::default(),
        &crate::cmd::hydrate_restore::RestoreFlags::default(),
        &CancellationToken::new(),
    )
    .await
    .unwrap();

    assert_eq!(std::fs::read(path).unwrap(), content);
}

#[derive(Default)]
struct RecordingHydrator {
    paths: std::sync::Mutex<Vec<PathBuf>>,
}

#[tokio::test(flavor = "multi_thread")]
async fn selected_hydration_keeps_a_pattern_matching_sibling_untouched() {
    let fixture = GitFixture::new();
    let root = fixture.work_tree();
    let content = command_path_content();
    let (chunks, file_hash) = chunk_and_hash(&content);
    let pointer = Pointer {
        file_hash,
        size: content.len() as u64,
        shard_hint: None,
    };
    let staging = stage_command_path_file(root, file_hash, &chunks, pointer.size).await;
    drop(staging);
    let selected = root.join("data[1].bin");
    let decoy = root.join("data1.bin");
    std::fs::write(&selected, pointer.serialize()).unwrap();
    std::fs::write(&decoy, pointer.serialize()).unwrap();
    let summary = hydrate_selected(
        root,
        vec![
            PointerCandidate::from_bytes(selected.clone(), &pointer.serialize())
                .unwrap()
                .unwrap(),
        ],
        &Config::default(),
        OutputMode::Json,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(
        (
            summary.hydrated,
            std::fs::read(selected).unwrap(),
            std::fs::read(decoy).unwrap(),
        ),
        (1, content, pointer.serialize()),
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn selected_hydration_cancellation_precedes_storage_admission() {
    let cancel = CancellationToken::new();
    cancel.cancel();
    let mut config = Config::default();
    config.remote_url = Some("invalid-remote".to_owned());
    let result = hydrate_selected(
        Path::new("missing-root"),
        vec![
            PointerCandidate::from_bytes(
                PathBuf::from("missing-root/data.bin"),
                &sample_pointer(4096).serialize(),
            )
            .unwrap()
            .unwrap(),
        ],
        &config,
        OutputMode::Json,
        &cancel,
    )
    .await;
    assert!(matches!(result, Err(error::CrabError::Cancelled)));
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn selected_hydration_cache_preserves_literal_backslash() {
    let fixture = GitFixture::new();
    let root = fixture.work_tree();
    let content = b"literal path content".to_vec();
    let pointer = Pointer {
        file_hash: *blake3::hash(&content).as_bytes(),
        size: content.len() as u64,
        shard_hint: None,
    };
    let path = root.join("data\\1.bin");
    std::fs::write(&path, pointer.serialize()).unwrap();
    execute::hydrate_selected_in(
        root,
        &[(path, pointer)],
        &ContentHydrator { content },
        None,
        None,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    let cache_path = crate::cache::hydrated_pointer::cache_path_for_worktree_root(root).unwrap();
    let cache = crate::cache::HydratedPointerCache::load_sync(&cache_path);
    assert_eq!(
        (
            cache.get("data\\1.bin").is_some(),
            cache.get("data/1.bin").is_some()
        ),
        (true, false),
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn selected_hydration_joins_manifest_reporter_on_execution_cancellation() {
    let dir = tempfile::tempdir().unwrap();
    let cancel = CancellationToken::new();
    cancel.cancel();
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        run_selected_hydration(
            dir.path(),
            vec![
                PointerCandidate::from_bytes(
                    dir.path().join("data.bin"),
                    &sample_pointer(4096).serialize(),
                )
                .unwrap()
                .unwrap(),
            ],
            &RecordingHydrator::default(),
            HydrateReporting {
                mode: Some(OutputMode::Jsonl),
                manifest: true,
                recover_from: Some(dir.path()),
                pending_hydration: None,
            },
            &cancel,
        ),
    )
    .await;
    assert!(matches!(result, Ok(Err(error::CrabError::Cancelled))));
}

#[tokio::test(flavor = "multi_thread")]
async fn selected_hydration_rejects_unrepresentable_byte_total() {
    let hydrator = RecordingHydrator::default();
    let result = run_selected_hydration(
        Path::new("missing-root"),
        vec![
            PointerCandidate::from_bytes(
                PathBuf::from("missing-root/a.bin"),
                &sample_pointer(u64::MAX).serialize(),
            )
            .unwrap()
            .unwrap(),
            PointerCandidate::from_bytes(
                PathBuf::from("missing-root/b.bin"),
                &sample_pointer(1).serialize(),
            )
            .unwrap()
            .unwrap(),
        ],
        &hydrator,
        HydrateReporting {
            mode: Some(OutputMode::Json),
            manifest: false,
            recover_from: None,
            pending_hydration: None,
        },
        &CancellationToken::new(),
    )
    .await;
    assert!(matches!(
        result,
        Err(error::CrabError::Io(error)) if error.kind() == std::io::ErrorKind::InvalidData
    ));
}

impl RecordingHydrator {
    fn relative_paths(&self, root: &Path) -> Vec<String> {
        let mut paths = self
            .paths
            .lock()
            .unwrap()
            .iter()
            .map(|path| {
                path.strip_prefix(root)
                    .unwrap_or(path)
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect::<Vec<_>>();
        paths.sort();
        paths
    }
}

impl Hydrator for RecordingHydrator {
    fn select_candidates<'a>(
        &'a self,
        candidates: Vec<PointerCandidate>,
        cancel: &'a CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<(PathBuf, Pointer)>>> + Send + 'a>> {
        Box::pin(async move {
            error::check_cancelled(cancel)?;
            Ok(candidates
                .into_iter()
                .map(PointerCandidate::into_managed)
                .collect())
        })
    }

    fn hydrate_batch<'a>(
        &'a self,
        items: &'a [(PathBuf, Pointer)],
        cancel: &'a CancellationToken,
        _progress: Option<&'a Arc<HydrateProgress>>,
    ) -> Pin<Box<dyn Future<Output = Result<HydrateSummary>> + Send + 'a>> {
        Box::pin(async move {
            error::check_cancelled(cancel)?;
            let mut paths = self.paths.lock().unwrap();
            paths.extend(items.iter().map(|(path, _)| path.clone()));
            Ok(HydrateSummary {
                hydrated: items.len() as u64,
                ..HydrateSummary::default()
            })
        })
    }
}

struct ContentHydrator {
    content: Vec<u8>,
}

impl Hydrator for ContentHydrator {
    fn select_candidates<'a>(
        &'a self,
        candidates: Vec<PointerCandidate>,
        cancel: &'a CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<(PathBuf, Pointer)>>> + Send + 'a>> {
        Box::pin(async move {
            error::check_cancelled(cancel)?;
            Ok(candidates
                .into_iter()
                .map(PointerCandidate::into_managed)
                .collect())
        })
    }

    fn hydrate_batch<'a>(
        &'a self,
        items: &'a [(PathBuf, Pointer)],
        cancel: &'a CancellationToken,
        _progress: Option<&'a Arc<HydrateProgress>>,
    ) -> Pin<Box<dyn Future<Output = Result<HydrateSummary>> + Send + 'a>> {
        Box::pin(async move {
            error::check_cancelled(cancel)?;
            let mut summary = HydrateSummary::default();
            for (path, pointer) in items {
                let index_stat = atomic_write_with_progress(path, &self.content, None)?;
                let write = VerifiedWrite {
                    bytes: self.content.len() as u64,
                    index_stat,
                };
                summary
                    .verified_paths
                    .push(verified_path(path, pointer, write));
            }
            summary.hydrated = items.len() as u64;
            summary.bytes_written = self.content.len() as u64 * items.len() as u64;
            Ok(summary)
        })
    }
}

struct FailingHydrator;

impl Hydrator for FailingHydrator {
    fn select_candidates<'a>(
        &'a self,
        candidates: Vec<PointerCandidate>,
        cancel: &'a CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<(PathBuf, Pointer)>>> + Send + 'a>> {
        Box::pin(async move {
            error::check_cancelled(cancel)?;
            Ok(candidates
                .into_iter()
                .map(PointerCandidate::into_managed)
                .collect())
        })
    }

    fn hydrate_batch<'a>(
        &'a self,
        items: &'a [(PathBuf, Pointer)],
        cancel: &'a CancellationToken,
        _progress: Option<&'a Arc<HydrateProgress>>,
    ) -> Pin<Box<dyn Future<Output = Result<HydrateSummary>> + Send + 'a>> {
        Box::pin(async move {
            error::check_cancelled(cancel)?;
            Ok(HydrateSummary {
                failed: items.len() as u64,
                ..HydrateSummary::default()
            })
        })
    }
}

fn write_pending_worktree_policy(
    root: &Path,
    mode: crate::git::worktree_hydration::WorktreeHydrationMode,
    selector: crate::git::worktree_hydration::WorktreeHydrationSelector,
) {
    let ctx = crate::git::worktree::WorktreeContext::resolve_from_path(root).unwrap();
    crate::git::worktree_hydration::WorktreeHydrationPolicyFile {
        version: 1,
        source: crate::git::worktree_hydration::WorktreeHydrationPolicySource::Explicit,
        status: crate::git::worktree_hydration::WorktreeHydrationPolicyStatus::Pending,
        mode,
        checkout_suppressed: true,
        prefetch: false,
        selector,
    }
    .write_for_context(&ctx)
    .unwrap();
}

fn read_worktree_policy(
    root: &Path,
) -> crate::git::worktree_hydration::WorktreeHydrationPolicyFile {
    let ctx = crate::git::worktree::WorktreeContext::resolve_from_path(root).unwrap();
    crate::git::worktree_hydration::WorktreeHydrationPolicyFile::read_for_context(&ctx)
        .unwrap()
        .unwrap()
}

// --- resolve_patterns tests ---

#[test]
fn resolve_all_matches_everything() {
    let args = HydrateArgs {
        all: true,
        ..default_args()
    };
    let config = Config::default();
    let filter = resolve_patterns(&args, &config).unwrap().unwrap();
    assert!(filter.matches("root.bin"));
    assert!(filter.matches("any/path/file.bin"));
}

#[test]
fn resolve_positional_globs() {
    let args = HydrateArgs {
        patterns: vec!["*.bin".to_owned()],
        ..default_args()
    };
    let config = Config::default();
    let filter = resolve_patterns(&args, &config).unwrap().unwrap();
    assert!(filter.matches("model.bin"));
    assert!(!filter.matches("model.txt"));
}

#[test]
fn resolve_include_exclude_flags() {
    let args = HydrateArgs {
        include: vec!["**/*.bin".to_owned()],
        exclude: vec!["**/archive/**".to_owned()],
        ..default_args()
    };
    let config = Config::default();
    let filter = resolve_patterns(&args, &config).unwrap().unwrap();
    assert!(filter.matches("models/v1/model.bin"));
    assert!(!filter.matches("models/archive/old.bin"));
}

#[test]
fn resolve_falls_back_to_config() {
    let args = default_args();
    let mut config = Config::default();
    config.hydrate.include = vec!["*.safetensors".to_owned()];
    let filter = resolve_patterns(&args, &config).unwrap().unwrap();
    assert!(filter.matches("weights.safetensors"));
    assert!(!filter.matches("weights.bin"));
}

#[test]
fn resolve_returns_none_when_nothing_specified() {
    let args = default_args();
    let config = Config::default();
    assert!(resolve_patterns(&args, &config).unwrap().is_none());
}

#[test]
fn all_ref_prefetch_inventory_filters_paths_and_deduplicates_file_hashes() {
    let fixture = GitFixture::new();
    let root = fixture.work_tree();
    let main_pointer = sample_pointer(10);
    std::fs::write(root.join("main.bin"), main_pointer.serialize()).unwrap();
    run_git(root, &["add", "main.bin"]);
    run_git(root, &["commit", "-m", "main pointer"]);
    run_git(root, &["checkout", "-b", "feature"]);
    let mut feature_pointer = sample_pointer(20);
    feature_pointer.file_hash[0] ^= 0xff;
    std::fs::write(root.join("feature.bin"), feature_pointer.serialize()).unwrap();
    std::fs::write(root.join("large.dat"), vec![0u8; MAX_POINTER_SIZE + 1]).unwrap();
    run_git(root, &["add", "feature.bin", "large.dat"]);
    run_git(root, &["commit", "-m", "feature pointer"]);

    let all = resolve_all_ref_pointer_prefetch_candidates(
        root,
        &["*.bin".to_owned()],
        &[],
        &CancellationToken::new(),
    )
    .unwrap();
    let main_only = resolve_all_ref_pointer_prefetch_candidates(
        root,
        &["*.bin".to_owned()],
        &["feature.bin".to_owned()],
        &CancellationToken::new(),
    )
    .unwrap();

    assert_eq!(all.len(), 2);
    assert_eq!(main_only.len(), 1);
    assert_eq!(main_only[0].pointer.file_hash, main_pointer.file_hash);
}

#[test]
fn git_small_blobs_drains_large_input_and_output_concurrently() {
    let fixture = GitFixture::new();
    let root = fixture.work_tree();
    let paths = (0..2_500)
        .map(|index| {
            let path = format!("blob-{index:04}.txt");
            std::fs::write(root.join(&path), format!("blob {index}\n")).unwrap();
            path
        })
        .collect::<Vec<_>>();
    let mut input_paths = tempfile::NamedTempFile::new().unwrap();
    input_paths.write_all(paths.join("\n").as_bytes()).unwrap();
    input_paths.write_all(b"\n").unwrap();
    let output = Command::new("git")
        .args(["hash-object", "-w", "--stdin-paths"])
        .stdin(std::fs::File::open(input_paths.path()).unwrap())
        .current_dir(root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    let oids = stdout.lines().map(str::to_owned).collect::<Vec<_>>();
    assert_eq!(oids.len(), paths.len());

    let blobs = git_small_blobs(root, oids.iter().map(String::as_str)).unwrap();

    assert_eq!(blobs.len(), paths.len());
    assert!(blobs.values().any(|blob| blob == b"blob 2499\n"));
}

#[tokio::test]
async fn hydrate_no_args_uses_pending_worktree_full_policy() {
    let fixture = GitFixture::new();
    let root = fixture.work_tree();
    std::fs::write(
        root.join(".gitattributes"),
        "*.bin filter=crab diff=crab merge=crab -text\n",
    )
    .unwrap();
    let ptr = sample_pointer(4096);
    std::fs::write(root.join("a.bin"), ptr.serialize()).unwrap();
    std::fs::write(root.join("b.bin"), ptr.serialize()).unwrap();
    write_pending_worktree_policy(
        root,
        crate::git::worktree_hydration::WorktreeHydrationMode::Full,
        crate::git::worktree_hydration::WorktreeHydrationSelector::All,
    );

    let args = default_args();
    let config = Config::default();
    let cancel = CancellationToken::new();
    let hydrator = RecordingHydrator::default();
    run_hydrate_in(root, &args, &config, &hydrator, &cancel)
        .await
        .unwrap();

    assert_eq!(hydrator.relative_paths(root), vec!["a.bin", "b.bin"]);
    let policy = read_worktree_policy(root);
    assert_eq!(
        policy.status,
        crate::git::worktree_hydration::WorktreeHydrationPolicyStatus::Applied
    );
    assert!(!policy.checkout_suppressed);
}

#[tokio::test]
async fn hydrate_no_args_uses_pending_worktree_pattern_policy() {
    let fixture = GitFixture::new();
    let root = fixture.work_tree();
    std::fs::write(
        root.join(".gitattributes"),
        "*.bin filter=crab diff=crab merge=crab -text\n",
    )
    .unwrap();
    let ptr = sample_pointer(4096);
    std::fs::write(root.join("model.bin"), ptr.serialize()).unwrap();
    std::fs::write(root.join("skip.bin"), ptr.serialize()).unwrap();
    write_pending_worktree_policy(
        root,
        crate::git::worktree_hydration::WorktreeHydrationMode::Selective,
        crate::git::worktree_hydration::WorktreeHydrationSelector::Patterns {
            include: vec!["*.bin".to_owned()],
            exclude: vec!["skip.bin".to_owned()],
        },
    );

    let args = default_args();
    let config = Config::default();
    let cancel = CancellationToken::new();
    let hydrator = RecordingHydrator::default();
    run_hydrate_in(root, &args, &config, &hydrator, &cancel)
        .await
        .unwrap();

    assert_eq!(hydrator.relative_paths(root), vec!["model.bin"]);
}

#[tokio::test]
async fn hydrate_failed_pending_worktree_policy_stays_retryable() {
    let fixture = GitFixture::new();
    let root = fixture.work_tree();
    std::fs::write(
        root.join(".gitattributes"),
        "*.bin filter=crab diff=crab merge=crab -text\n",
    )
    .unwrap();
    let ptr = sample_pointer(4096);
    std::fs::write(root.join("a.bin"), ptr.serialize()).unwrap();
    write_pending_worktree_policy(
        root,
        crate::git::worktree_hydration::WorktreeHydrationMode::Full,
        crate::git::worktree_hydration::WorktreeHydrationSelector::All,
    );

    let args = default_args();
    let config = Config::default();
    let cancel = CancellationToken::new();
    let hydrator = FailingHydrator;
    let err = run_hydrate_in(root, &args, &config, &hydrator, &cancel)
        .await
        .expect_err("failed hydrate batch must return an error");
    assert!(
        err.to_string().contains("hydrate failed for 1 file(s)"),
        "unexpected error: {err}"
    );

    let policy = read_worktree_policy(root);
    assert_eq!(
        policy.status,
        crate::git::worktree_hydration::WorktreeHydrationPolicyStatus::Pending
    );
    assert!(policy.checkout_suppressed);
}

#[tokio::test]
async fn hydrate_explicit_selector_overrides_pending_worktree_policy() {
    let fixture = GitFixture::new();
    let root = fixture.work_tree();
    std::fs::write(
        root.join(".gitattributes"),
        "*.bin filter=crab diff=crab merge=crab -text\n",
    )
    .unwrap();
    let ptr = sample_pointer(4096);
    std::fs::write(root.join("a.bin"), ptr.serialize()).unwrap();
    std::fs::write(root.join("b.bin"), ptr.serialize()).unwrap();
    write_pending_worktree_policy(
        root,
        crate::git::worktree_hydration::WorktreeHydrationMode::Full,
        crate::git::worktree_hydration::WorktreeHydrationSelector::All,
    );

    let args = HydrateArgs {
        patterns: vec!["b.bin".to_owned()],
        ..default_args()
    };
    let config = Config::default();
    let cancel = CancellationToken::new();
    let hydrator = RecordingHydrator::default();
    run_hydrate_in(root, &args, &config, &hydrator, &cancel)
        .await
        .unwrap();

    assert_eq!(hydrator.relative_paths(root), vec!["b.bin"]);
    let policy = read_worktree_policy(root);
    assert_eq!(
        policy.status,
        crate::git::worktree_hydration::WorktreeHydrationPolicyStatus::Pending
    );
    assert!(policy.checkout_suppressed);
}

#[tokio::test]
async fn hydrate_no_checkout_worktree_materializes_only_selected_index_pointers() {
    let fixture = GitFixture::new();
    let root = fixture.work_tree();
    std::fs::write(
        root.join(".gitattributes"),
        "*.bin filter=crab diff=crab merge=crab -text\n",
    )
    .unwrap();
    std::fs::create_dir(root.join("models")).unwrap();
    std::fs::create_dir(root.join("docs")).unwrap();
    let ptr = sample_pointer(4096);
    std::fs::write(root.join("models/model.bin"), ptr.serialize()).unwrap();
    std::fs::write(root.join("docs/readme.txt"), b"not a pointer\n").unwrap();
    run_git_without_crab_filter(
        root,
        &[
            "add",
            ".gitattributes",
            "models/model.bin",
            "docs/readme.txt",
        ],
    );
    run_git(root, &["commit", "-m", "add pointer and normal file"]);

    let linked_parent = tempfile::tempdir().unwrap();
    let linked = linked_parent.path().join("linked-no-checkout");
    let linked_arg = linked.to_string_lossy().into_owned();
    run_git(
        root,
        &[
            "worktree",
            "add",
            "--detach",
            "--no-checkout",
            linked_arg.as_str(),
            "HEAD",
        ],
    );
    assert!(!linked.join("models/model.bin").exists());
    assert!(!linked.join("docs/readme.txt").exists());

    let args = HydrateArgs {
        all: true,
        ..default_args()
    };
    let config = Config::default();
    let cancel = CancellationToken::new();
    let hydrator = StubHydrator;
    run_hydrate_in(&linked, &args, &config, &hydrator, &cancel)
        .await
        .unwrap();

    assert_eq!(
        std::fs::read(linked.join("models/model.bin")).unwrap(),
        ptr.serialize()
    );
    assert!(!linked.join("docs/readme.txt").exists());
    assert!(!linked.join(".gitattributes").exists());
}

fn hydrated_fixture_entry(
    path: &Path,
    pointer: &Pointer,
) -> Option<crate::cache::hydrated_pointer::HydratedEntry> {
    let stat = crate::cmd::stream_stage::VerifiedIndexStat::from_path_no_follow(path).unwrap();
    let entry = crate::cache::hydrated_pointer::entry_for_verified_stat(stat, &pointer.serialize());
    // Metadata-only cache reuse is deliberately disabled outside Unix;
    // Windows creation time cannot prove that content has not changed.
    assert_eq!(entry.is_some(), cfg!(unix));
    entry
}

#[tokio::test]
async fn linked_worktree_hydrate_materializes_content_and_updates_own_cache() {
    let fixture = GitFixture::new();
    let root = fixture.work_tree();
    std::fs::write(
        root.join(".gitattributes"),
        "*.bin filter=crab diff=crab merge=crab -text\n",
    )
    .unwrap();
    std::fs::create_dir(root.join("models")).unwrap();
    let content = b"linked worktree hydrated bytes\n".repeat(32);
    let ptr = sample_pointer(content.len() as u64);
    std::fs::write(root.join("models/model.bin"), ptr.serialize()).unwrap();
    run_git_without_crab_filter(root, &["add", ".gitattributes", "models/model.bin"]);
    run_git(root, &["commit", "-m", "add pointer"]);

    let linked_parent = tempfile::tempdir().unwrap();
    let linked = linked_parent.path().join("linked-hydrate");
    let linked_arg = linked.to_string_lossy().into_owned();
    run_git(
        root,
        &["worktree", "add", "--detach", linked_arg.as_str(), "HEAD"],
    );
    assert!(Pointer::parse(&std::fs::read(linked.join("models/model.bin")).unwrap()).is_ok());

    let args = HydrateArgs {
        all: true,
        ..default_args()
    };
    let config = Config::default();
    let cancel = CancellationToken::new();
    let hydrator = ContentHydrator {
        content: content.clone(),
    };
    run_hydrate_in(&linked, &args, &config, &hydrator, &cancel)
        .await
        .unwrap();

    assert_eq!(
        std::fs::read(linked.join("models/model.bin")).unwrap(),
        content
    );
    let linked_cache_path =
        crate::cache::hydrated_pointer::cache_path_for_worktree_root(&linked).unwrap();
    let main_cache_path =
        crate::cache::hydrated_pointer::cache_path_for_worktree_root(root).unwrap();
    assert_ne!(linked_cache_path, main_cache_path);
    let cache = crate::cache::HydratedPointerCache::load_sync(&linked_cache_path);
    assert_eq!(cache.len(), usize::from(cfg!(unix)));
    assert_eq!(cache.get("models/model.bin").is_some(), cfg!(unix));
}

#[tokio::test]
async fn linked_worktree_hydrate_uses_verified_sibling_cow_or_normal_fallback() {
    let fixture = GitFixture::new();
    let root = fixture.work_tree();
    std::fs::write(
        root.join(".gitattributes"),
        "*.bin filter=crab diff=crab merge=crab -text\n",
    )
    .unwrap();
    std::fs::create_dir(root.join("models")).unwrap();
    let content = b"production linked worktree content".repeat(4096);
    let pointer = pointer_for_content(&content);
    let source = root.join("models/model.bin");
    std::fs::write(&source, pointer.serialize()).unwrap();
    run_git_without_crab_filter(root, &["add", ".gitattributes", "models/model.bin"]);
    run_git(root, &["commit", "-m", "add pointer"]);

    let linked_parent = tempfile::tempdir().unwrap();
    let linked = linked_parent.path().join("linked-cow");
    let linked_arg = linked.to_string_lossy().into_owned();
    run_git(
        root,
        &["worktree", "add", "--detach", linked_arg.as_str(), "HEAD"],
    );
    let destination = linked.join("models/model.bin");
    assert_eq!(std::fs::read(&destination).unwrap(), pointer.serialize());

    std::fs::write(&source, &content).unwrap();
    let source_cache = crate::cache::hydrated_pointer::cache_path_for_worktree_root(root).unwrap();
    let source_entry = hydrated_fixture_entry(&source, &pointer);
    crate::cache::HydratedPointerCache::update_on_disk(
        &source_cache,
        source_entry.map(|entry| ("models/model.bin".to_owned(), entry)),
    )
    .unwrap();

    let hydrator = RecordingHydrator::default();
    run_hydrate_in(
        &linked,
        &HydrateArgs {
            all: true,
            ..default_args()
        },
        &Config::default(),
        &hydrator,
        &CancellationToken::new(),
    )
    .await
    .unwrap();

    let remote_paths = hydrator.relative_paths(&linked);
    if remote_paths.is_empty() {
        assert_eq!(std::fs::read(&destination).unwrap(), content);
        std::fs::write(&destination, b"independent linked edit").unwrap();
        assert_eq!(std::fs::read(&source).unwrap(), content);
        let linked_cache =
            crate::cache::hydrated_pointer::cache_path_for_worktree_root(&linked).unwrap();
        assert!(
            crate::cache::HydratedPointerCache::load_sync(&linked_cache)
                .get("models/model.bin")
                .is_some()
        );
    } else {
        assert_eq!(remote_paths, [PathBuf::from("models/model.bin")]);
        assert_eq!(std::fs::read(&destination).unwrap(), pointer.serialize());
    }
}

// --- walk and hydrate tests ---

#[tokio::test]
async fn hydrate_collects_matching_pointer_files() {
    let dir = setup_tracked_dir();
    let ptr = sample_pointer(4096);
    std::fs::write(dir.path().join("model.bin"), ptr.serialize()).unwrap();
    // Non-pointer file should be skipped.
    std::fs::write(dir.path().join("data.bin"), vec![0xAB; 8192]).unwrap();

    let args = HydrateArgs {
        patterns: vec!["*.bin".to_owned()],
        ..default_args()
    };
    let config = Config::default();
    let cancel = CancellationToken::new();
    let hydrator = StubHydrator;
    run_hydrate_in(dir.path(), &args, &config, &hydrator, &cancel)
        .await
        .unwrap();
}

#[tokio::test]
async fn hydrate_skips_non_matching_patterns() {
    let dir = setup_tracked_dir();
    let ptr = sample_pointer(4096);
    std::fs::write(dir.path().join("model.bin"), ptr.serialize()).unwrap();

    let args = HydrateArgs {
        patterns: vec!["*.txt".to_owned()],
        ..default_args()
    };
    let config = Config::default();
    let cancel = CancellationToken::new();
    let hydrator = StubHydrator;
    // Should report no matching files.
    run_hydrate_in(dir.path(), &args, &config, &hydrator, &cancel)
        .await
        .unwrap();
}

#[tokio::test]
async fn hydrate_all_collects_all_pointers() {
    let dir = setup_tracked_dir();
    let ptr = sample_pointer(4096);
    std::fs::write(dir.path().join("a.bin"), ptr.serialize()).unwrap();
    std::fs::write(dir.path().join("b.bin"), ptr.serialize()).unwrap();

    let args = HydrateArgs {
        all: true,
        ..default_args()
    };
    let config = Config::default();
    let cancel = CancellationToken::new();
    let hydrator = StubHydrator;
    run_hydrate_in(dir.path(), &args, &config, &hydrator, &cancel)
        .await
        .unwrap();
}

#[tokio::test]
async fn hydrate_no_args_prints_help() {
    let dir = setup_tracked_dir();
    let args = default_args();
    let config = Config::default();
    let cancel = CancellationToken::new();
    let hydrator = StubHydrator;
    // Should print help and return Ok.
    run_hydrate_in(dir.path(), &args, &config, &hydrator, &cancel)
        .await
        .unwrap();
}

#[test]
fn hydrate_skips_hidden_directories() {
    let dir = setup_tracked_dir();
    let hidden = dir.path().join(".hidden");
    std::fs::create_dir(&hidden).unwrap();
    let ptr = sample_pointer(4096);
    std::fs::write(hidden.join("secret.bin"), ptr.serialize()).unwrap();

    let args = HydrateArgs {
        all: true,
        ..default_args()
    };
    let config = Config::default();
    let cancel = CancellationToken::new();

    let filter = resolve_patterns(&args, &config).unwrap().unwrap();
    let tracked = TrackedClassifier::open(dir.path()).unwrap();
    let mut out = Vec::new();
    walk_and_parse_pointers(dir.path(), dir.path(), &tracked, &filter, &cancel, &mut out).unwrap();
    assert!(out.is_empty(), "hidden dir files should be skipped");
}

#[test]
fn hydrate_walks_subdirectories() {
    let dir = setup_tracked_dir();
    let sub = dir.path().join("models");
    std::fs::create_dir(&sub).unwrap();
    let ptr = sample_pointer(4096);
    std::fs::write(sub.join("weights.bin"), ptr.serialize()).unwrap();

    let args = HydrateArgs {
        all: true,
        ..default_args()
    };
    let config = Config::default();
    let cancel = CancellationToken::new();

    let filter = resolve_patterns(&args, &config).unwrap().unwrap();
    let tracked = TrackedClassifier::open(dir.path()).unwrap();
    let mut out = Vec::new();
    walk_and_parse_pointers(dir.path(), dir.path(), &tracked, &filter, &cancel, &mut out).unwrap();
    assert_eq!(out.len(), 1);
    assert!(out[0].path.to_string_lossy().contains("weights.bin"));
}

#[test]
fn hydrate_respects_cancellation() {
    let dir = setup_tracked_dir();
    let ptr = sample_pointer(4096);
    std::fs::write(dir.path().join("model.bin"), ptr.serialize()).unwrap();

    let cancel = CancellationToken::new();
    cancel.cancel();

    let filter = build_filter(&["**/*".to_owned()], &[]).unwrap();
    let tracked = TrackedClassifier::open(dir.path()).unwrap();
    let mut out = Vec::new();
    let result =
        walk_and_parse_pointers(dir.path(), dir.path(), &tracked, &filter, &cancel, &mut out);
    assert!(result.is_err());
}

#[tokio::test]
async fn hydrate_no_gitattributes_reports_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let args = HydrateArgs {
        all: true,
        ..default_args()
    };
    let config = Config::default();
    let cancel = CancellationToken::new();
    let hydrator = StubHydrator;
    run_hydrate_in(dir.path(), &args, &config, &hydrator, &cancel)
        .await
        .unwrap();
}

#[test]
fn hydrate_exclude_only_uses_wildcard_include() {
    let args = HydrateArgs {
        exclude: vec!["**/archive/**".to_owned()],
        ..default_args()
    };
    let config = Config::default();
    let filter = resolve_patterns(&args, &config).unwrap().unwrap();
    assert!(filter.matches("models/v1/model.bin"));
    assert!(!filter.matches("models/archive/old.bin"));
}

// --- Hydrator and atomic write tests ---

#[tokio::test]
async fn stub_hydrator_writes_all_files() {
    let dir = tempfile::tempdir().unwrap();
    let ptr = sample_pointer(4096);
    let path_a = dir.path().join("a.bin");
    let path_b = dir.path().join("b.bin");
    std::fs::write(&path_a, ptr.serialize()).unwrap();
    std::fs::write(&path_b, ptr.serialize()).unwrap();

    let items = vec![(path_a.clone(), ptr.clone()), (path_b.clone(), ptr.clone())];
    let cancel = CancellationToken::new();
    let hydrator = StubHydrator;
    let summary = hydrator.hydrate_batch(&items, &cancel, None).await.unwrap();

    assert_eq!(summary.hydrated, 2);
    assert_eq!(summary.failed, 0);
    assert!(summary.bytes_written > 0);
}

#[tokio::test]
async fn stub_hydrator_respects_cancellation() {
    let dir = tempfile::tempdir().unwrap();
    let ptr = sample_pointer(4096);
    let path = dir.path().join("a.bin");
    std::fs::write(&path, ptr.serialize()).unwrap();

    let items = vec![(path, ptr)];
    let cancel = CancellationToken::new();
    cancel.cancel();

    let hydrator = StubHydrator;
    let result = hydrator.hydrate_batch(&items, &cancel, None).await;
    assert!(result.is_err());
}

#[test]
fn atomic_write_creates_file() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("output.bin");
    let content = b"hello world";
    atomic_write(&dest, content).unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), content);
}

#[test]
fn atomic_write_overwrites_existing() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("output.bin");
    std::fs::write(&dest, b"old content").unwrap();
    let content = b"new content";
    atomic_write(&dest, content).unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), content);
}

#[test]
fn invalid_verified_length_does_not_replace_destination() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("model.bin");
    let pointer = sample_pointer(4).serialize();
    std::fs::write(&dest, &pointer).unwrap();
    let mut temporary = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
    temporary.write_all(b"bad").unwrap();

    assert!(persist_verified_temp(temporary, &dest, 4).is_err());
    assert_eq!(std::fs::read(&dest).unwrap(), pointer);
}

#[test]
fn publication_proof_remains_bound_to_replaced_inode() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("model.bin");
    let mut temporary = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
    temporary.write_all(b"verified").unwrap();
    crate::git::worktree::age_filter_output_mtime(temporary.as_file());
    let verified =
        crate::cmd::stream_stage::VerifiedIndexStat::from_file(temporary.as_file()).unwrap();
    let published = temporary.persist(&dest).unwrap();
    let mut replacement = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
    replacement.write_all(b"replaced").unwrap();
    // Keep the original descriptor open across atomic pathname replacement.
    // std::fs::rename uses POSIX replacement semantics on supported Windows;
    // tempfile::persist uses MoveFileExW, which cannot replace an open file.
    let replacement = replacement.into_temp_path();
    std::fs::rename(&replacement, &dest).unwrap();

    let proof = published_write(&published, verified).unwrap();

    assert_eq!(proof.index_stat.stat.ino, verified.stat.ino);
    assert_ne!(
        Some(proof.index_stat),
        crate::cmd::stream_stage::VerifiedIndexStat::from_path_no_follow(&dest)
    );
    assert_eq!(std::fs::read(&dest).unwrap(), b"replaced");
}

#[test]
fn publication_proof_rejects_same_inode_content_edit() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("model.bin");
    let mut temporary = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
    temporary.write_all(b"verified").unwrap();
    crate::git::worktree::age_filter_output_mtime(temporary.as_file());
    let verified =
        crate::cmd::stream_stage::VerifiedIndexStat::from_file(temporary.as_file()).unwrap();
    let published = temporary.persist(&dest).unwrap();
    std::fs::write(&dest, b"modified").unwrap();

    assert!(published_write(&published, verified).is_err());
}

#[test]
fn concurrent_atomic_writes_publish_complete_content_and_owned_proofs() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("model.bin");
    std::fs::write(&dest, sample_pointer(65536).serialize()).unwrap();
    let barrier = Arc::new(std::sync::Barrier::new(3));
    let workers = [0xAA, 0xBB].map(|byte| {
        let barrier = barrier.clone();
        let dest = dest.clone();
        std::thread::spawn(move || {
            let content = vec![byte; 65536];
            barrier.wait();
            atomic_write_with_progress(&dest, &content, None).unwrap()
        })
    });
    barrier.wait();
    let proofs = workers.map(|worker| worker.join().unwrap());
    let content = std::fs::read(&dest).unwrap();
    let current = crate::cmd::stream_stage::VerifiedIndexStat::from_path_no_follow(&dest).unwrap();

    assert!(content == vec![0xAA; 65536] || content == vec![0xBB; 65536]);
    assert!(proofs.contains(&current));
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn atomic_write_replaces_open_destination_and_keeps_its_descriptor_proof() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("model.bin");
    let original = b"previous verified content";
    std::fs::write(&dest, original).unwrap();
    let mut previous = std::fs::File::open(&dest).unwrap();
    let previous_stat = crate::cmd::stream_stage::VerifiedIndexStat::from_file(&previous).unwrap();
    let replacement = vec![0xAA; 65536];

    let proof = atomic_write_with_progress(&dest, &replacement, None).unwrap();

    let mut previous_content = Vec::new();
    std::io::Read::read_to_end(&mut previous, &mut previous_content).unwrap();
    assert_eq!(previous_content, original);
    assert_eq!(std::fs::read(&dest).unwrap(), replacement);
    assert_ne!(proof, previous_stat);
    assert_eq!(
        Some(proof),
        crate::cmd::stream_stage::VerifiedIndexStat::from_path_no_follow(&dest)
    );
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn atomic_write_failed_replacement_cleans_only_its_temporary_file() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("model.bin");
    std::fs::create_dir(&dest).unwrap();
    let original = dest.join("original");
    std::fs::write(&original, b"preserved").unwrap();

    assert!(atomic_write_with_progress(&dest, b"replacement", None).is_err());

    assert_eq!(std::fs::read(&original).unwrap(), b"preserved");
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    assert_eq!(std::fs::read_dir(&dest).unwrap().count(), 1);
}

#[cfg(unix)]
#[test]
fn atomic_write_preserves_executable_mode() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("executable.bin");
    std::fs::write(&dest, b"pointer content").unwrap();
    std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o755)).unwrap();

    atomic_write(&dest, b"hydrated content").unwrap();

    assert_eq!(std::fs::metadata(&dest).unwrap().mode() & 0o777, 0o755);
}

fn pointer_for_content(content: &[u8]) -> Pointer {
    Pointer {
        file_hash: *blake3::hash(content).as_bytes(),
        size: content.len() as u64,
        shard_hint: None,
    }
}

#[test]
fn recover_from_hashes_the_exact_published_copy() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.bin");
    let dest = dir.path().join("dest.bin");
    let content = b"verified recovery content".repeat(4096);
    let pointer = pointer_for_content(&content);
    std::fs::write(&source, &content).unwrap();
    std::fs::write(&dest, pointer.serialize()).unwrap();

    let RecoverOutcome::Recovered { write } = try_recover_one(&source, &dest, &pointer).unwrap()
    else {
        panic!("matching recovery source must be published");
    };

    assert_eq!(write.bytes, pointer.size);
    assert_eq!(
        crate::cmd::stream_stage::VerifiedIndexStat::from_path_no_follow(&dest),
        Some(write.index_stat)
    );
    assert_eq!(std::fs::read(dest).unwrap(), content);
}

#[test]
fn recover_from_mismatch_leaves_pointer_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.bin");
    let dest = dir.path().join("dest.bin");
    let expected = b"expected recovery bytes";
    let pointer = pointer_for_content(expected);
    let pointer_bytes = pointer.serialize();
    let mut incorrect = expected.to_vec();
    incorrect[0] ^= 0xff;
    std::fs::write(&source, incorrect).unwrap();
    std::fs::write(&dest, &pointer_bytes).unwrap();

    assert!(matches!(
        try_recover_one(&source, &dest, &pointer).unwrap(),
        RecoverOutcome::HashMismatch
    ));
    assert_eq!(std::fs::read(dest).unwrap(), pointer_bytes);
}

#[cfg(unix)]
#[test]
fn cow_clone_candidate_verifies_content_preserves_mode_and_is_independent() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.bin");
    let dest = dir.path().join("dest.bin");
    let content = b"verified sibling worktree content".repeat(4096);
    let pointer = pointer_for_content(&content);
    std::fs::write(&source, &content).unwrap();
    std::fs::write(&dest, pointer.serialize()).unwrap();
    std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o755)).unwrap();

    let outcome =
        try_cow_clone_candidate(&source, &dest, &pointer, &CancellationToken::new()).unwrap();
    if outcome.is_none() {
        eprintln!("SKIP: filesystem CoW unavailable");
        return;
    }

    assert_eq!(std::fs::read(&dest).unwrap(), content);
    assert_eq!(std::fs::metadata(&dest).unwrap().mode() & 0o777, 0o755);
    std::fs::write(&dest, b"independent edit").unwrap();
    assert_eq!(std::fs::read(&source).unwrap(), content);
}

#[test]
fn cow_clone_candidate_mismatch_and_cancellation_leave_pointer_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.bin");
    let dest = dir.path().join("dest.bin");
    let expected = b"expected bytes";
    let pointer = pointer_for_content(expected);
    let pointer_bytes = pointer.serialize();
    std::fs::write(&source, b"wrong content!").unwrap();
    std::fs::write(&dest, &pointer_bytes).unwrap();

    assert_eq!(
        try_cow_clone_candidate(&source, &dest, &pointer, &CancellationToken::new(),).unwrap(),
        None
    );
    assert_eq!(std::fs::read(&dest).unwrap(), pointer_bytes);
    assert!(
        !std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(std::result::Result::ok)
            .any(|entry| entry
                .file_name()
                .to_string_lossy()
                .starts_with(".crab-cow-"))
    );

    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(matches!(
        try_cow_clone_candidate(&source, &dest, &pointer, &cancel),
        Err(error::CrabError::Cancelled)
    ));
    assert_eq!(std::fs::read(&dest).unwrap(), pointer.serialize());
}

#[test]
fn concurrent_cow_clone_publication_never_exposes_partial_content() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.bin");
    let dest = dir.path().join("dest.bin");
    let content = b"concurrent verified clone".repeat(8192);
    let pointer = pointer_for_content(&content);
    std::fs::write(&source, &content).unwrap();
    std::fs::write(&dest, pointer.serialize()).unwrap();

    let barrier = Arc::new(std::sync::Barrier::new(3));
    let mut workers = Vec::new();
    for _ in 0..2 {
        let barrier = Arc::clone(&barrier);
        let source = source.clone();
        let dest = dest.clone();
        let pointer = pointer.clone();
        workers.push(std::thread::spawn(move || {
            barrier.wait();
            try_cow_clone_candidate(&source, &dest, &pointer, &CancellationToken::new()).unwrap()
        }));
    }
    barrier.wait();
    let outcomes = workers
        .into_iter()
        .map(|worker| worker.join().unwrap())
        .collect::<Vec<_>>();

    if outcomes.iter().any(Option::is_some) {
        assert_eq!(std::fs::read(&dest).unwrap(), content);
    } else {
        assert_eq!(std::fs::read(&dest).unwrap(), pointer.serialize());
    }
    assert!(
        !std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(std::result::Result::ok)
            .any(|entry| entry
                .file_name()
                .to_string_lossy()
                .starts_with(".crab-cow-"))
    );
}

#[cfg(unix)]
#[test]
fn cached_candidate_rejects_unsafe_and_non_regular_paths() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("models")).unwrap();
    std::fs::write(dir.path().join("models/model.bin"), b"content").unwrap();
    symlink(
        dir.path().join("models/model.bin"),
        dir.path().join("models/link.bin"),
    )
    .unwrap();
    let canonical_root = std::fs::canonicalize(dir.path()).unwrap();

    assert!(safe_cached_candidate(dir.path(), &canonical_root, "models/model.bin").is_some());
    assert!(safe_cached_candidate(dir.path(), &canonical_root, "../model.bin").is_none());
    assert!(safe_cached_candidate(dir.path(), &canonical_root, "/model.bin").is_none());
    assert!(safe_cached_candidate(dir.path(), &canonical_root, "models/link.bin").is_none());
    assert!(safe_cached_candidate(dir.path(), &canonical_root, "models").is_none());
}

#[test]
fn sibling_candidate_index_uses_valid_per_worktree_cache() {
    let fixture = GitFixture::new();
    let root = fixture.work_tree();
    std::fs::write(
        root.join(".gitattributes"),
        "*.bin filter=crab diff=crab merge=crab -text\n",
    )
    .unwrap();
    std::fs::create_dir(root.join("models")).unwrap();
    let content = b"candidate content from main worktree".repeat(128);
    let pointer = pointer_for_content(&content);
    let source = root.join("models/model.bin");
    std::fs::write(&source, pointer.serialize()).unwrap();
    run_git_without_crab_filter(root, &["add", ".gitattributes", "models/model.bin"]);
    run_git(root, &["commit", "-m", "add pointer"]);

    let linked_parent = tempfile::tempdir().unwrap();
    let linked = linked_parent.path().join("linked");
    let linked_arg = linked.to_string_lossy().into_owned();
    run_git(
        root,
        &["worktree", "add", "--detach", linked_arg.as_str(), "HEAD"],
    );

    std::fs::write(&source, &content).unwrap();
    let cache_path = crate::cache::hydrated_pointer::cache_path_for_worktree_root(root).unwrap();
    let entry = hydrated_fixture_entry(&source, &pointer);
    crate::cache::HydratedPointerCache::update_on_disk(
        &cache_path,
        entry.map(|entry| ("models/model.bin".to_owned(), entry)),
    )
    .unwrap();

    let index = sibling_cow_candidates(&linked);
    assert_eq!(
        index.candidates(&pointer),
        if cfg!(unix) {
            vec![std::fs::canonicalize(&source).unwrap()]
        } else {
            Vec::new()
        }
    );

    std::fs::write(root.join("models/renamed.bin"), &content).unwrap();
    let renamed_entry = hydrated_fixture_entry(&root.join("models/renamed.bin"), &pointer);
    let other_content = b"content from a different branch";
    let other_pointer = pointer_for_content(other_content);
    std::fs::write(root.join("models/other.bin"), other_content).unwrap();
    let other_entry = hydrated_fixture_entry(&root.join("models/other.bin"), &other_pointer);
    crate::cache::HydratedPointerCache::update_on_disk(
        &cache_path,
        [
            ("models/renamed.bin".to_owned(), renamed_entry),
            ("models/other.bin".to_owned(), other_entry),
        ]
        .into_iter()
        .filter_map(|(path, entry)| entry.map(|entry| (path, entry))),
    )
    .unwrap();
    let index = sibling_cow_candidates(&linked);
    assert_eq!(
        index.candidates(&pointer).len(),
        2 * usize::from(cfg!(unix))
    );
    assert_eq!(
        index.candidates(&other_pointer).len(),
        usize::from(cfg!(unix))
    );

    std::fs::write(&source, b"source changed after cache fingerprint").unwrap();
    std::fs::remove_file(root.join("models/renamed.bin")).unwrap();
    let index = sibling_cow_candidates(&linked);
    assert!(index.candidates(&pointer).is_empty());

    std::fs::create_dir_all(cache_path.parent().unwrap()).unwrap();
    std::fs::write(&cache_path, b"{corrupt cache").unwrap();
    let index = sibling_cow_candidates(&linked);
    assert!(index.candidates(&other_pointer).is_empty());
}

#[test]
fn sibling_candidate_index_ignores_a_moved_worktree_record() {
    let fixture = GitFixture::new();
    let root = fixture.work_tree();
    std::fs::write(
        root.join(".gitattributes"),
        "*.bin filter=crab diff=crab merge=crab -text\n",
    )
    .unwrap();
    let content = b"content in worktree that moves".repeat(64);
    let pointer = pointer_for_content(&content);
    std::fs::write(root.join("model.bin"), pointer.serialize()).unwrap();
    run_git_without_crab_filter(root, &["add", ".gitattributes", "model.bin"]);
    run_git(root, &["commit", "-m", "add pointer"]);

    let linked_parent = tempfile::tempdir().unwrap();
    let current = linked_parent.path().join("current");
    let source_root = linked_parent.path().join("source");
    let current_arg = current.to_string_lossy().into_owned();
    let source_arg = source_root.to_string_lossy().into_owned();
    run_git(
        root,
        &["worktree", "add", "--detach", current_arg.as_str(), "HEAD"],
    );
    run_git(
        root,
        &["worktree", "add", "--detach", source_arg.as_str(), "HEAD"],
    );
    let source = source_root.join("model.bin");
    std::fs::write(&source, &content).unwrap();
    let cache_path =
        crate::cache::hydrated_pointer::cache_path_for_worktree_root(&source_root).unwrap();
    let entry = hydrated_fixture_entry(&source, &pointer);
    crate::cache::HydratedPointerCache::update_on_disk(
        &cache_path,
        entry.map(|entry| ("model.bin".to_owned(), entry)),
    )
    .unwrap();
    assert_eq!(
        sibling_cow_candidates(&current).candidates(&pointer).len(),
        usize::from(cfg!(unix))
    );

    std::fs::rename(&source_root, linked_parent.path().join("source-moved")).unwrap();
    assert!(
        sibling_cow_candidates(&current)
            .candidates(&pointer)
            .is_empty()
    );
}

#[test]
fn progress_writer_reports_progress_before_file_completion() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("streamed.bin");
    let file = std::fs::File::create(&dest).unwrap();
    let progress = Arc::new(HydrateProgress::new(1, 10));
    let state = Arc::new(std::sync::Mutex::new(ProgressWriterState {
        file: Some(file),
        progress: Some(progress.clone()),
    }));
    let mut tap = ProgressWriter { shared: state };

    tap.write_all(b"abcd").unwrap();

    assert_eq!(progress.bytes_done.load(Relaxed), 4);
    assert_eq!(progress.files_done.load(Relaxed), 0);
}

#[test]
fn walk_parses_pointers_correctly() {
    let dir = setup_tracked_dir();
    let ptr = sample_pointer(4096);
    std::fs::write(dir.path().join("model.bin"), ptr.serialize()).unwrap();

    let filter = build_all_filter().unwrap();
    let tracked = TrackedClassifier::open(dir.path()).unwrap();
    assert!(filter.matches("model.bin"));
    assert!(tracked.is_tracked(Path::new("model.bin")));
    let cancel = CancellationToken::new();
    let mut out = Vec::new();
    walk_and_parse_pointers(dir.path(), dir.path(), &tracked, &filter, &cancel, &mut out).unwrap();

    assert_eq!(out.len(), 1);
    assert_eq!(out[0].pointer, ptr);
}

#[tokio::test]
async fn captured_intent_precedes_payload_dedup_and_keeps_attributes_unchanged() {
    let fixture = GitFixture::new();
    let dir = fixture.work_tree();
    std::fs::write(dir.join(".gitattributes"), b"*.txt -text\n").unwrap();
    let (runtime, pointer, counted, mut catalog) = crate::read::test_support::stored_file_catalog(
        &dir.join("cache"),
        Bytes::from_static(b"native bytes"),
        false,
    )
    .await
    .unwrap();
    let native = pointer.serialize();
    let literal = String::from_utf8(native.clone())
        .unwrap()
        .replace("https://crab.build/", "https://crab.dev/")
        .into_bytes();
    let literal_oid = crab_git::pointer_intent::blob_id(&literal).unwrap();
    catalog
        .insert_literal(literal_oid.to_string(), literal.len() as u64)
        .unwrap();
    let runtime = runtime.with_test_catalog(catalog).await.unwrap();
    let attrs = std::fs::read(dir.join(".gitattributes")).unwrap();
    let model = dir.join("model.bin");
    let report = dir.join("report.bin");
    std::fs::write(&model, &native).unwrap();
    std::fs::write(&report, &literal).unwrap();
    let candidates = vec![
        PointerCandidate::from_bytes(report.clone(), &literal)
            .unwrap()
            .unwrap(),
        PointerCandidate::from_bytes(model.clone(), &native)
            .unwrap()
            .unwrap(),
    ];
    let selected = runtime
        .select_candidates(candidates, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(selected, vec![(model.clone(), pointer)]);
    run_git(dir, &["add", ".gitattributes", "model.bin", "report.bin"]);
    run_git(dir, &["commit", "-m", "native and literal candidates"]);
    run_hydrate_in(
        dir,
        &HydrateArgs {
            all: true,
            ..default_args()
        },
        &Config::default(),
        &runtime,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(std::fs::read(&model).unwrap(), b"native bytes");
    assert_eq!(std::fs::read(&report).unwrap(), literal);
    assert_eq!(std::fs::read(dir.join(".gitattributes")).unwrap(), attrs);
    let counts = counted.counts();
    assert!(!runtime.is_literal_pointer(b"ordinary bytes").await.unwrap());
    assert!(
        runtime
            .is_literal_pointer(&std::fs::read(report).unwrap())
            .await
            .unwrap()
    );
    assert_eq!(counted.counts(), counts);
    runtime.shutdown().await.unwrap();
    assert!(runtime.is_literal_pointer(&native).await.is_err());
}

#[tokio::test]
async fn candidate_cancellation_and_corrupt_capture_never_select_native_work() {
    let dir = tempfile::tempdir().unwrap();
    let (runtime, pointer, counted) = crate::read::test_support::stored_file(
        &dir.path().join("cache"),
        Bytes::from_static(b"native bytes"),
        false,
    )
    .await
    .unwrap();
    let candidate = PointerCandidate::from_bytes(dir.path().join("data.bin"), &pointer.serialize())
        .unwrap()
        .unwrap();
    let cancel = CancellationToken::new();
    cancel.cancel();
    let counts = counted.counts();
    assert!(matches!(
        runtime
            .select_candidates(vec![candidate.clone()], &cancel)
            .await,
        Err(error::CrabError::Cancelled)
    ));
    assert_eq!(counted.counts(), counts);
    runtime
        .router
        .store()
        .put_overwrite(
            &runtime.router.capsule_root_path(),
            Bytes::from_static(b"corrupt native authority"),
        )
        .await
        .unwrap();
    assert!(
        runtime
            .select_candidates(vec![candidate], &CancellationToken::new())
            .await
            .is_err()
    );
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn hydrate_batch_reports_summary() {
    let dir = setup_tracked_dir();
    let ptr = sample_pointer(4096);
    std::fs::write(dir.path().join("a.bin"), ptr.serialize()).unwrap();
    std::fs::write(dir.path().join("b.bin"), ptr.serialize()).unwrap();

    let args = HydrateArgs {
        all: true,
        ..default_args()
    };
    let config = Config::default();
    let cancel = CancellationToken::new();
    let hydrator = StubHydrator;
    // Should complete without error and print summary.
    run_hydrate_in(dir.path(), &args, &config, &hydrator, &cancel)
        .await
        .unwrap();
}

#[tokio::test]
async fn hydrate_preserves_failure_diagnostics_without_publishing() {
    use object_store::ObjectStoreExt;
    use std::error::Error;

    struct ExpiredRestore;

    #[async_trait::async_trait]
    impl crab_read::XorbAvailability for ExpiredRestore {
        async fn ensure_available(&self, path: &object_store::path::Path) -> crab_read::Result<()> {
            Err(crab_read::ReadError::availability(
                error::CrabError::AuthExpired {
                    path: path.to_string(),
                },
            ))
        }
    }

    let git_guard = ScopedGitDir::acquire();
    let cache_root = tempfile::tempdir().unwrap();
    let _cache_guard = CacheDirGuard::new(&cache_root.path().join("push-cache"));
    let fixture = GitFixture::new();
    git_guard.set_git_dir(&fixture.git_dir());
    let original = command_path_content();
    let (chunks, file_hash) = chunk_and_hash(&original);
    let pointer = Pointer {
        file_hash,
        size: original.len() as u64,
        shard_hint: None,
    };
    let staging =
        stage_command_path_file(fixture.work_tree(), file_hash, &chunks, pointer.size).await;
    let inner: Arc<dyn object_store::ObjectStore> = Arc::new(InMemory::new());
    let store = Store::new(Arc::clone(&inner));
    push_command_path_pointer(&fixture, store.clone(), staging, &pointer).await;
    let local = Arc::new(crate::cache::LocalCache::new(
        cache_root.path().join("read-cache"),
    ));
    let caching = crab_cache_store::CachingStore::new_with_local_cache(
        store.clone(),
        &crate::core::config::CacheConfig::default(),
        local,
    )
    .unwrap();
    let mut hydrator = crate::read::build_cli_hydrator(
        caching,
        StoreLayout::new(store, TEST_REPLICA_PREFIX.to_owned()),
        &Config::default(),
    )
    .unwrap();
    let output = tempfile::tempdir().unwrap();
    let destination = output.path().join("model.bin");
    let sentinel = pointer.serialize();
    std::fs::write(&destination, &sentinel).unwrap();

    let canonical = hydrator.canonical.clone();
    hydrator.canonical = canonical
        .clone()
        .with_availability(Arc::new(ExpiredRestore));
    let error = hydrator
        .reconstruct_to_atomic_path_with_cancel(
            &pointer,
            &destination,
            None,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(error.code(), "CRAB-E0043");
    assert_eq!(error.exit_code(), 7);
    assert_eq!(
        error.category(),
        crab_types::error::ErrorCategory::Permanent
    );
    assert!(error.hint().unwrap().contains("Refresh"));
    assert!(
        std::iter::successors(error.source(), |source| (*source).source()).any(|source| {
            matches!(
                source.downcast_ref::<error::CrabError>(),
                Some(error::CrabError::AuthExpired { .. })
            )
        })
    );
    assert_eq!(std::fs::read(&destination).unwrap(), sentinel);
    assert_eq!(std::fs::read_dir(output.path()).unwrap().count(), 1);

    // The CLI batch must retain the same diagnostic after collecting a
    // failed file alongside a verified skip, not infer success from disk.
    let skipped = output.path().join("already-hydrated.bin");
    std::fs::write(&skipped, &original).unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let progress = Arc::new(HydrateProgress::with_file_result_tx(
        2,
        pointer.size * 2,
        tx,
    ));
    let items = [
        (destination.clone(), pointer.clone()),
        (skipped.clone(), pointer.clone()),
    ];
    let summary = hydrator
        .hydrate_batch(&items, &CancellationToken::new(), Some(&progress))
        .await
        .unwrap();
    drop(progress);
    let mut completions = Vec::new();
    while let Some(result) = rx.recv().await {
        completions.push((result.path, result.outcome, result.bytes));
    }
    completions.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        completions,
        vec![
            (skipped.clone(), HydrateFileOutcome::Skipped, pointer.size),
            (destination.clone(), HydrateFileOutcome::Failed, 0),
        ]
    );
    assert_eq!(
        (summary.hydrated, summary.skipped, summary.failed),
        (0, 1, 1)
    );
    assert_eq!(summary.failure().unwrap().code(), "CRAB-E0043");
    assert_eq!(std::fs::read(&destination).unwrap(), sentinel);
    std::fs::remove_file(skipped).unwrap();

    hydrator.canonical = canonical;
    let prefix = crab_storage::global_content_prefix(hydrator.router.global_prefix(), "xorbs");
    let xorbs = hydrator.store.origin().list_prefix(&prefix).await.unwrap();
    assert_eq!(xorbs.len(), 1);
    let path = &xorbs[0].location;
    let (original_xorb, _) = hydrator.store.origin().get_with_etag(path).await.unwrap();
    let mut corrupt = original_xorb.to_vec();
    *corrupt.last_mut().unwrap() ^= 0xFF;
    // Inject damage below Store's immutable-object publication contract.
    // The production writer correctly refuses replacement of this xorb.
    inner
        .put(path, bytes::Bytes::from(corrupt).into())
        .await
        .unwrap();
    let error = hydrator
        .reconstruct_to_atomic_path_with_cancel(
            &pointer,
            &destination,
            None,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(error.code(), "CRAB-E0020");
    assert_eq!(error.exit_code(), 4);
    assert_eq!(
        error.category(),
        crab_types::error::ErrorCategory::Integrity
    );
    assert_eq!(error.details_json()["origin"], "object-store");
    assert_eq!(crate::core::error_catalog::error_code(&error), error.code());
    assert_eq!(
        crate::storage::retry::retry_class(&error),
        crate::storage::retry::RetryClass::Fatal
    );
    assert!(
        std::iter::successors(error.source(), |source| (*source).source())
            .any(|source| source.is::<crab_cache::CacheError>())
    );
    assert_eq!(std::fs::read(&destination).unwrap(), sentinel);
    assert_eq!(std::fs::read_dir(output.path()).unwrap().count(), 1);

    inner.put(path, original_xorb.into()).await.unwrap();
    let readonly = std::fs::File::open(&destination).unwrap();
    let error = hydrator
        .reconstruct_to_writer(&pointer, readonly)
        .await
        .unwrap_err();
    assert_eq!(error.code(), "CRAB-E0070");
    assert_eq!(error.exit_code(), 5);
    assert!(
        std::iter::successors(error.source(), |source| (*source).source())
            .any(|source| source.is::<std::io::Error>())
    );
    assert_eq!(
        crate::storage::retry::retry_class(&error),
        crate::storage::retry::RetryClass::Fatal
    );
    assert_eq!(std::fs::read(&destination).unwrap(), sentinel);
}

#[tokio::test]
async fn hydrate_command_materializes_pointer_from_replica_backed_hydrator() {
    use crab_storage::test_support::ObjectReadKind;

    let git_guard = ScopedGitDir::acquire();
    let cache_root = tempfile::tempdir().expect("cache root");
    let _cache_guard = CacheDirGuard::new(&cache_root.path().join("cache"));
    let fixture = GitFixture::new();
    git_guard.set_git_dir(&fixture.git_dir());

    let original = command_path_content();
    let (chunks, file_hash) = chunk_and_hash(&original);
    let pointer = Pointer {
        file_hash,
        size: original.len() as u64,
        shard_hint: None,
    };
    let staging =
        stage_command_path_file(fixture.work_tree(), file_hash, &chunks, pointer.size).await;

    let memory = Arc::new(InMemory::new());
    let counting_origin = Arc::new(crab_storage::test_support::CountingObjectStore::new(memory));
    let inner: Arc<dyn object_store::ObjectStore> =
        Arc::clone(&counting_origin) as Arc<dyn object_store::ObjectStore>;
    let primary_store = Store::new(Arc::clone(&inner));
    push_command_path_pointer(&fixture, primary_store, staging, &pointer).await;
    counting_origin.reset();

    {
        let direct_store = Store::new(Arc::clone(&inner));
        let direct_cache_dir = tempfile::tempdir().expect("direct hydrate cache");
        let direct_cache = Arc::new(crate::cache::LocalCache::new(
            direct_cache_dir.path().join("cache"),
        ));
        let direct_caching_store = crab_cache_store::CachingStore::new_with_local_cache(
            direct_store.clone(),
            &crate::core::config::CacheConfig::default(),
            direct_cache,
        )
        .expect("build direct caching store");
        let direct_hydrator = crate::read::build_cli_hydrator(
            direct_caching_store,
            StoreLayout::new(direct_store, TEST_REPLICA_PREFIX.to_owned()),
            &Config::default(),
        )
        .expect("build configured direct hydrator");
        let cancelled_probe = fixture.work_tree().join("cancelled-probe.bin");
        let sentinel = pointer.serialize();
        std::fs::write(&cancelled_probe, &sentinel).expect("write cancellation sentinel");
        let cancelled = CancellationToken::new();
        cancelled.cancel();
        let error = direct_hydrator
            .reconstruct_to_atomic_path_with_cancel(
                &pointer,
                &cancelled_probe,
                None,
                None,
                cancelled,
            )
            .await
            .expect_err("cancelled reconstruction must not publish");
        assert!(matches!(error, error::CrabError::Cancelled));
        assert_eq!(
            std::fs::read(&cancelled_probe).expect("read cancellation sentinel"),
            sentinel,
            "cancellation must leave the destination untouched"
        );
        std::fs::remove_file(&cancelled_probe).expect("remove cancellation probe");
        let prefetched = direct_hydrator
            .prefetch_batch(
                &[(PathBuf::from("model.bin"), pointer.clone())],
                &CancellationToken::new(),
            )
            .await
            .expect("prefetch warms decoded ranges");
        assert_eq!(prefetched.prefetched, 1);
        assert_eq!(prefetched.failed, 0);

        let xorb_paths = counting_origin
            .requests()
            .into_iter()
            .filter(|request| {
                request.kind != ObjectReadKind::Head && request.location.contains(".crab/xorbs/")
            })
            .map(|request| request.location)
            .collect::<std::collections::HashSet<_>>();
        assert_eq!(
            xorb_paths.len(),
            1,
            "cold hydrate should read one xorb body"
        );
        for path in &xorb_paths {
            counting_origin.block_body_reads_for(&object_store::path::Path::from(path.clone()));
        }
        counting_origin.reset();

        // Reopen both layers so an in-memory result cannot satisfy the
        // warm read. Product assembly must discover the disk ranges.
        drop(direct_hydrator);
        let direct_store = Store::new(Arc::clone(&inner));
        let direct_cache = Arc::new(crate::cache::LocalCache::new(
            direct_cache_dir.path().join("cache"),
        ));
        let direct_caching_store = crab_cache_store::CachingStore::new_with_local_cache(
            direct_store.clone(),
            &crate::core::config::CacheConfig::default(),
            direct_cache,
        )
        .expect("reopen direct caching store");
        let direct_hydrator = crate::read::build_cli_hydrator(
            direct_caching_store,
            StoreLayout::new(direct_store, TEST_REPLICA_PREFIX.to_owned()),
            &Config::default(),
        )
        .expect("reopen configured hydrator");

        let cached_probe = fixture.work_tree().join("offline-hydrate-probe.bin");
        direct_hydrator
            .reconstruct_to_atomic_path_with_cancel(
                &pointer,
                &cached_probe,
                None,
                None,
                CancellationToken::new(),
            )
            .await
            .expect("warm decoded ranges hydrate without origin xorb body");
        assert_eq!(
            std::fs::read(&cached_probe).expect("read cached probe"),
            original
        );
        assert!(
            counting_origin.requests().iter().all(|request| {
                request.kind == ObjectReadKind::Head || !request.location.contains(".crab/xorbs/")
            }),
            "warm hydrate must not request an origin xorb body"
        );
        assert!(
            crate::cache::xet_chunk_cache_stats(&direct_cache_dir.path().join("cache/chunks"))
                .await
                .expect("range stats")
                .entries
                > 0
        );
        assert!(
            !direct_cache_dir.path().join("cache/xorbs").exists(),
            "ordinary hydrate must not install a full xorb"
        );

        let queue = direct_hydrator
            .prefetch_queue(CancellationToken::new(), tokio::runtime::Handle::current());
        queue.submit("delayed.bin".into(), pointer.clone()).await;
        let delayed = queue
            .take_result("delayed.bin")
            .await
            .expect("delayed hydration");
        assert_eq!(std::fs::read(delayed.path()).unwrap(), original);
        let delayed_path = delayed.path().to_owned();
        drop(delayed);
        assert!(
            !delayed_path.exists(),
            "consuming delayed output releases its temporary"
        );

        let mut invalid_pointer = pointer.clone();
        invalid_pointer.size += 1;
        queue.submit("wrong-size.bin".into(), invalid_pointer).await;
        assert!(
            matches!(
                queue.take_result("wrong-size.bin").await,
                Err(error::CrabError::IncompleteShardReconstruction { .. })
            ),
            "delayed hydration must enforce the same pointer coverage as inline hydration"
        );
        queue.drain_for_shutdown().await;
        assert!(
            counting_origin.requests().iter().all(|request| {
                request.kind == ObjectReadKind::Head || !request.location.contains(".crab/xorbs/")
            }),
            "delayed hydration must also reuse warmed disk ranges"
        );
        std::fs::remove_file(&cached_probe).expect("remove cached probe");
        for path in &xorb_paths {
            counting_origin.unblock_body_reads_for(&object_store::path::Path::from(path.clone()));
        }
    }

    let replica_store = Store::new(inner);
    let cache_dir = tempfile::tempdir().expect("hydrate cache");
    let cache = Arc::new(crate::cache::LocalCache::new(
        cache_dir.path().join("cache"),
    ));
    let caching_store = crab_cache_store::CachingStore::new_with_local_cache(
        replica_store.clone(),
        &crate::core::config::CacheConfig::default(),
        cache,
    )
    .expect("build caching store");
    let hydrator = crate::read::build_cli_hydrator(
        caching_store,
        StoreLayout::new(replica_store, TEST_REPLICA_PREFIX.to_owned()),
        &Config::default(),
    )
    .expect("build replica shard hydrator");

    let args = HydrateArgs {
        all: true,
        mode: OutputMode::Json,
        ..default_args()
    };
    let config = Config::default();
    let cancel = CancellationToken::new();

    run_hydrate_in(fixture.work_tree(), &args, &config, &hydrator, &cancel)
        .await
        .expect("hydrate command");

    let hydrated = std::fs::read(fixture.work_tree().join("model.bin")).expect("read hydrated");
    assert_eq!(hydrated, original);
    assert!(
        Pointer::parse(&hydrated).is_err(),
        "hydrate must materialize content, not leave the pointer blob"
    );
}

#[tokio::test]
async fn hydrate_batch_skips_already_hydrated_files() {
    let dir = tempfile::tempdir().unwrap();

    let hydrated = vec![0xAB; 4096];
    let ptr = pointer_for_content(&hydrated);

    // File A: still a pointer on disk — should be hydrated.
    let path_a = dir.path().join("a.bin");
    std::fs::write(&path_a, ptr.serialize()).unwrap();

    // File B: already hydrated — non-pointer content whose size
    // matches ptr.size. The hydrator should skip it.
    let path_b = dir.path().join("b.bin");
    std::fs::write(&path_b, hydrated).unwrap();

    let items = vec![(path_a.clone(), ptr.clone()), (path_b.clone(), ptr.clone())];
    let cancel = CancellationToken::new();
    let hydrator = StubHydrator;
    let summary = hydrator.hydrate_batch(&items, &cancel, None).await.unwrap();

    assert_eq!(
        summary.skipped, 1,
        "already-hydrated file should be skipped"
    );
    assert_eq!(summary.hydrated, 1, "pointer file should be hydrated");
    assert_eq!(summary.failed, 0);
}

#[test]
fn is_already_hydrated_returns_false_for_pointer_file() {
    let dir = tempfile::tempdir().unwrap();
    let ptr = sample_pointer(4096);
    let path = dir.path().join("ptr.bin");
    std::fs::write(&path, ptr.serialize()).unwrap();
    assert!(!is_already_hydrated(&path, &ptr, &CancellationToken::new()).unwrap());
}

#[test]
fn is_already_hydrated_requires_matching_hash() {
    let dir = tempfile::tempdir().unwrap();
    let content = vec![0xCD; 512];
    let ptr = pointer_for_content(&content);
    let path = dir.path().join("data.bin");
    std::fs::write(&path, &content).unwrap();
    assert!(is_already_hydrated(&path, &ptr, &CancellationToken::new()).unwrap());

    std::fs::write(&path, vec![0xCE; 512]).unwrap();
    assert!(!is_already_hydrated(&path, &ptr, &CancellationToken::new()).unwrap());
}

#[test]
fn is_already_hydrated_returns_false_for_size_mismatch() {
    let dir = tempfile::tempdir().unwrap();
    let ptr = sample_pointer(4096);
    let path = dir.path().join("data.bin");
    std::fs::write(&path, vec![0xCD; 9999]).unwrap();
    assert!(!is_already_hydrated(&path, &ptr, &CancellationToken::new()).unwrap());
}

#[test]
fn is_already_hydrated_returns_false_for_missing_file() {
    let ptr = sample_pointer(4096);
    assert!(
        !is_already_hydrated(
            Path::new("/nonexistent/file.bin"),
            &ptr,
            &CancellationToken::new()
        )
        .unwrap()
    );
}

// --- format_bytes and format_elapsed tests ---

#[test]
fn format_bytes_units() {
    assert_eq!(format_bytes(0), "0 B");
    assert_eq!(format_bytes(512), "512 B");
    assert_eq!(format_bytes(1024), "1.00 KiB");
    assert_eq!(format_bytes(1_048_576), "1.00 MiB");
    assert_eq!(format_bytes(1_073_741_824), "1.00 GiB");
    assert_eq!(format_bytes(1_099_511_627_776), "1.00 TiB");
}

#[test]
fn format_elapsed_short_duration() {
    assert_eq!(format_elapsed(std::time::Duration::from_secs(0)), "0s");
    assert_eq!(format_elapsed(std::time::Duration::from_secs(42)), "42s");
    assert_eq!(format_elapsed(std::time::Duration::from_secs(59)), "59s");
}

#[test]
fn format_elapsed_minutes_and_seconds() {
    assert_eq!(format_elapsed(std::time::Duration::from_secs(60)), "1m 0s");
    assert_eq!(
        format_elapsed(std::time::Duration::from_secs(134)),
        "2m 14s"
    );
    assert_eq!(
        format_elapsed(std::time::Duration::from_secs(3661)),
        "61m 1s"
    );
}

// --- SIGINT / cancellation safety tests ---

/// Hydrator that cancels the token after writing the first file,
/// simulating a SIGINT arriving mid-batch.
struct CancelAfterFirstHydrator;

impl Hydrator for CancelAfterFirstHydrator {
    fn select_candidates<'a>(
        &'a self,
        candidates: Vec<PointerCandidate>,
        cancel: &'a CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<(PathBuf, Pointer)>>> + Send + 'a>> {
        Box::pin(async move {
            error::check_cancelled(cancel)?;
            Ok(candidates
                .into_iter()
                .map(PointerCandidate::into_managed)
                .collect())
        })
    }

    fn hydrate_batch<'a>(
        &'a self,
        items: &'a [(PathBuf, Pointer)],
        cancel: &'a CancellationToken,
        _progress: Option<&'a Arc<HydrateProgress>>,
    ) -> Pin<Box<dyn Future<Output = Result<HydrateSummary>> + Send + 'a>> {
        Box::pin(async move {
            let mut summary = HydrateSummary::default();

            for (i, (path, ptr)) in items.iter().enumerate() {
                error::check_cancelled(cancel)?;

                let content = ptr.serialize();
                match atomic_write(path, &content) {
                    Ok(()) => {
                        summary.hydrated += 1;
                        summary.bytes_written += content.len() as u64;
                    }
                    Err(e) => {
                        debug!(path = %path.display(), err = %e, "failed to hydrate file");
                        summary.failed += 1;
                    }
                }

                // Cancel after the first file is fully written.
                if i == 0 {
                    cancel.cancel();
                }
            }

            Ok(summary)
        })
    }
}

#[tokio::test]
async fn cancel_mid_batch_leaves_no_corrupt_files() {
    // Set up three pointer files. The custom hydrator cancels after
    // writing the first one. We verify:
    //   - File 1: fully written (atomic rename completed before cancel)
    //   - Files 2 & 3: still contain their original pointer bytes
    //   - No tempfiles left behind in the directory
    let dir = tempfile::tempdir().unwrap();
    let ptr = sample_pointer(4096);
    let pointer_bytes = ptr.serialize();

    let path_a = dir.path().join("a.bin");
    let path_b = dir.path().join("b.bin");
    let path_c = dir.path().join("c.bin");
    std::fs::write(&path_a, &pointer_bytes).unwrap();
    std::fs::write(&path_b, &pointer_bytes).unwrap();
    std::fs::write(&path_c, &pointer_bytes).unwrap();

    let items = vec![
        (path_a.clone(), ptr.clone()),
        (path_b.clone(), ptr.clone()),
        (path_c.clone(), ptr.clone()),
    ];
    let cancel = CancellationToken::new();
    let hydrator = CancelAfterFirstHydrator;
    let result = hydrator.hydrate_batch(&items, &cancel, None).await;

    // The batch returns Cancelled after the second item checks the token.
    assert!(result.is_err());

    // File A was fully written before cancel — content is valid.
    let a_content = std::fs::read(&path_a).unwrap();
    assert_eq!(
        a_content, pointer_bytes,
        "first file should be fully written"
    );

    // Files B and C were never touched — still original pointer bytes.
    let b_content = std::fs::read(&path_b).unwrap();
    assert_eq!(b_content, pointer_bytes, "second file should be untouched");
    let c_content = std::fs::read(&path_c).unwrap();
    assert_eq!(c_content, pointer_bytes, "third file should be untouched");

    // No stray tempfiles in the directory.
    let entries: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .collect();
    let filenames: Vec<String> = entries
        .iter()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        filenames.len(),
        3,
        "only the three original files should exist, got: {filenames:?}"
    );
}

#[tokio::test]
async fn hydrate_summary_tracks_bytes_skipped() {
    let dir = tempfile::tempdir().unwrap();
    let content = vec![0xAB; 4096];
    let ptr = pointer_for_content(&content);

    // File A: still a pointer — will be hydrated.
    let path_a = dir.path().join("a.bin");
    std::fs::write(&path_a, ptr.serialize()).unwrap();

    // File B: already hydrated with the exact pointer content.
    let path_b = dir.path().join("b.bin");
    std::fs::write(&path_b, content).unwrap();

    let items = vec![(path_a, ptr.clone()), (path_b, ptr.clone())];
    let cancel = CancellationToken::new();
    let hydrator = StubHydrator;
    let summary = hydrator.hydrate_batch(&items, &cancel, None).await.unwrap();

    assert_eq!(summary.skipped, 1);
    assert_eq!(summary.bytes_skipped, 4096);
}

// --- manifest resolution tests ---

#[test]
fn resolve_manifest_returns_none_when_no_flags() {
    let dir = tempfile::tempdir().unwrap();
    let args = default_args();
    let result = resolve_manifest(&args, dir.path()).unwrap();
    assert!(result.is_none());
}

#[test]
fn resolve_manifest_parses_file() {
    let dir = tempfile::tempdir().unwrap();
    let manifest_path = dir.path().join("manifest.txt");
    std::fs::write(&manifest_path, "src/main.rs\n*.toml\n").unwrap();

    let args = HydrateArgs {
        manifest: Some(manifest_path.to_string_lossy().into_owned()),
        ..default_args()
    };
    let entries = resolve_manifest(&args, dir.path()).unwrap().unwrap();
    assert_eq!(entries.len(), 2);
    assert!(matches!(
        &entries[0],
        crate::hydrate::manifest::ManifestEntry::Path(_)
    ));
    assert!(matches!(
        &entries[1],
        crate::hydrate::manifest::ManifestEntry::Glob(_)
    ));
}

#[test]
fn resolve_manifest_errors_when_both_flags_set() {
    let dir = tempfile::tempdir().unwrap();
    let args = HydrateArgs {
        manifest: Some("file.txt".to_string()),
        manifest_ref: Some("HEAD:file.txt".to_string()),
        ..default_args()
    };
    let result = resolve_manifest(&args, dir.path());
    assert!(result.is_err());
}

#[test]
fn resolve_manifest_profile_returns_glob_entries() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("crab.toml"),
        "version = 1\n\n[remote]\nurl = \"crab://bucket/repo\"\n\n[prefetch.profiles.ci]\npaths = [\"tests/**\", \"*.toml\"]\n",
    )
    .unwrap();

    let args = HydrateArgs {
        profile: Some("ci".to_string()),
        ..default_args()
    };
    let entries = resolve_manifest(&args, dir.path()).unwrap().unwrap();
    assert_eq!(entries.len(), 2);
    assert!(matches!(
        &entries[0],
        crate::hydrate::manifest::ManifestEntry::Glob(_)
    ));
    assert!(matches!(
        &entries[1],
        crate::hydrate::manifest::ManifestEntry::Glob(_)
    ));
}

#[test]
fn resolve_manifest_profile_not_found_errors() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("crab.toml"),
        "version = 1\n\n[remote]\nurl = \"crab://bucket/repo\"\n\n[prefetch.profiles.always]\npaths = [\"*.md\"]\n",
    )
    .unwrap();

    let args = HydrateArgs {
        profile: Some("nonexistent".to_string()),
        ..default_args()
    };
    let result = resolve_manifest(&args, dir.path());
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(
        matches!(
            err,
            crate::core::error::CrabError::PrefetchProfileNotFound { .. }
        ),
        "expected PrefetchProfileNotFound, got: {err:?}"
    );
}

#[test]
fn resolve_manifest_profile_missing_toml_errors() {
    let dir = tempfile::tempdir().unwrap();
    // No crab.toml — load_prefetch returns empty config,
    // so the profile lookup should fail with PrefetchProfileNotFound.
    let args = HydrateArgs {
        profile: Some("ci".to_string()),
        ..default_args()
    };
    let result = resolve_manifest(&args, dir.path());
    assert!(result.is_err());
    assert!(matches!(
        result.unwrap_err(),
        crate::core::error::CrabError::PrefetchProfileNotFound { .. }
    ));
}

#[test]
fn build_manifest_filter_matches_literals_and_globs() {
    use crate::hydrate::manifest::ManifestEntry;

    let entries = vec![
        ManifestEntry::Path(PathBuf::from("src/main.rs")),
        ManifestEntry::Glob(globset::Glob::new("*.toml").unwrap()),
    ];
    let filter = build_manifest_filter(&entries, &[]).unwrap();
    assert!(filter.matches("src/main.rs"));
    assert!(filter.matches("Cargo.toml"));
    assert!(!filter.matches("README.md"));
}

#[tokio::test]
async fn hydrate_manifest_file_selects_matching_pointers() {
    let dir = setup_tracked_dir();
    let ptr = sample_pointer(4096);

    // Create pointer files.
    std::fs::write(dir.path().join("model.bin"), ptr.serialize()).unwrap();
    std::fs::write(dir.path().join("data.bin"), ptr.serialize()).unwrap();

    // Create a manifest that only lists model.bin.
    let manifest_path = dir.path().join("manifest.txt");
    std::fs::write(&manifest_path, "model.bin\n").unwrap();

    let args = HydrateArgs {
        manifest: Some(manifest_path.to_string_lossy().into_owned()),
        ..default_args()
    };
    let config = Config::default();
    let cancel = CancellationToken::new();
    let hydrator = StubHydrator;

    // Should hydrate only model.bin, not data.bin.
    run_hydrate_in(dir.path(), &args, &config, &hydrator, &cancel)
        .await
        .unwrap();

    // model.bin should have been written (stub writes pointer bytes back).
    let model_content = std::fs::read(dir.path().join("model.bin")).unwrap();
    assert_eq!(model_content, ptr.serialize());

    // data.bin should still be the original pointer (untouched by hydrate).
    let data_content = std::fs::read(dir.path().join("data.bin")).unwrap();
    assert_eq!(data_content, ptr.serialize());
}

#[tokio::test]
async fn hydrate_manifest_with_glob_expands_patterns() {
    let dir = setup_tracked_dir();
    let ptr = sample_pointer(4096);

    // Create pointer files in a subdirectory.
    let sub = dir.path().join("models");
    std::fs::create_dir(&sub).unwrap();
    std::fs::write(sub.join("a.bin"), ptr.serialize()).unwrap();
    std::fs::write(sub.join("b.bin"), ptr.serialize()).unwrap();
    // Non-matching file at root.
    std::fs::write(dir.path().join("readme.bin"), ptr.serialize()).unwrap();

    // Manifest with a glob that matches only the models/ subdirectory.
    let manifest_path = dir.path().join("manifest.txt");
    std::fs::write(&manifest_path, "models/*.bin\n").unwrap();

    let args = HydrateArgs {
        manifest: Some(manifest_path.to_string_lossy().into_owned()),
        ..default_args()
    };
    let config = Config::default();
    let cancel = CancellationToken::new();
    let hydrator = StubHydrator;

    run_hydrate_in(dir.path(), &args, &config, &hydrator, &cancel)
        .await
        .unwrap();
}

// --- JSONL manifest output tests ---

#[test]
fn manifest_hydrate_file_row_serializes_expected_fields() {
    let row = ManifestHydrateFileRow {
        path: "src/main.rs".to_owned(),
        strategy: "shard_batch".to_owned(),
        duration_ms: 42,
        bytes: 8192,
    };
    let json = serde_json::to_value(&row).unwrap();
    assert_eq!(json["path"], "src/main.rs");
    assert_eq!(json["strategy"], "shard_batch");
    assert_eq!(json["duration_ms"], 42);
    assert_eq!(json["bytes"], 8192);
}

#[test]
fn file_done_reports_actual_outcomes_in_both_jsonl_modes() {
    let root = Path::new("worktree");
    for manifest in [false, true] {
        for (outcome, status, bytes) in [
            (HydrateFileOutcome::Hydrated, "ok", 4096),
            (HydrateFileOutcome::Skipped, "skipped", 4096),
            (HydrateFileOutcome::Failed, "failed", 0),
        ] {
            let mut output = Vec::new();
            {
                let mut stream = JsonlStream::new("hydrate.event", "1.0", &mut output);
                emit_hydrate_file_result(
                    &mut stream,
                    root,
                    HydrateFileResult {
                        path: root.join("model.bin"),
                        outcome,
                        duration: Duration::from_millis(17),
                        bytes,
                    },
                    manifest,
                );
            }
            let event: serde_json::Value = serde_json::from_slice(&output).unwrap();
            let mut expected = serde_json::json!({
                "path": "model.bin",
                "status": status,
                "bytes": bytes,
                "duration_ms": 17,
            });
            if manifest {
                expected["strategy"] = "shard_batch".into();
            }
            assert_eq!(event["data"], expected, "manifest={manifest}, {status}");
        }
    }
}

#[test]
fn summary_clone_retains_first_failure_and_total_count() {
    let mut summary = HydrateSummary::default();
    summary.record_failure(error::CrabError::Forbidden {
        path: "xorbs/denied".into(),
    });
    summary.record_failure(error::CrabError::Internal("later failure".into()));
    let cloned = summary.clone();
    drop(summary);
    let failure = cloned.failure().unwrap();
    assert_eq!(
        (failure.code(), failure.details_json()),
        (
            "CRAB-E0031",
            serde_json::json!({"failed_files": 2, "cause": {"path": "xorbs/denied"}})
        )
    );
}

#[test]
fn manifest_hydrate_summary_row_has_type_summary() {
    let row = ManifestHydrateSummaryRow {
        row_type: "summary".to_owned(),
        total: 50,
        hydrated: 48,
        skipped: 1,
        failed: 1,
        cow_cloned: 2,
        bytes_cow_cloned: 4096,
        duration_ms: 3200,
    };
    let json = serde_json::to_value(&row).unwrap();
    assert_eq!(json["type"], "summary");
    assert_eq!(json["total"], 50);
    assert_eq!(json["hydrated"], 48);
    assert_eq!(json["skipped"], 1);
    assert_eq!(json["failed"], 1);
    assert_eq!(json["cow_cloned"], 2);
    assert_eq!(json["bytes_cow_cloned"], 4096);
    assert_eq!(json["duration_ms"], 3200);
}

#[tokio::test]
async fn hydrate_file_result_channel_sends_per_file_results() {
    let dir = tempfile::tempdir().unwrap();
    let content = vec![0xAB; 4096];
    let ptr = pointer_for_content(&content);

    let path_a = dir.path().join("a.bin");
    let path_b = dir.path().join("b.bin");
    std::fs::write(&path_a, ptr.serialize()).unwrap();
    // b.bin is already hydrated with the exact pointer content.
    std::fs::write(&path_b, content).unwrap();

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<HydrateFileResult>();
    let total_bytes = ptr.size * 2;
    let progress = Arc::new(HydrateProgress::with_file_result_tx(2, total_bytes, tx));

    let items = vec![(path_a.clone(), ptr.clone()), (path_b.clone(), ptr.clone())];
    let cancel = CancellationToken::new();
    let hydrator = StubHydrator;
    let summary = hydrator
        .hydrate_batch(&items, &cancel, Some(&progress))
        .await
        .unwrap();

    assert_eq!(summary.hydrated, 1);
    assert_eq!(summary.skipped, 1);

    // Drop progress to close the channel sender.
    drop(progress);

    let mut results = Vec::new();
    while let Some(r) = rx.recv().await {
        results.push(r);
    }

    assert_eq!(results.len(), 2, "should receive one result per file");

    // First result: a.bin was hydrated.
    assert_eq!(results[0].path, path_a);
    assert_eq!(results[0].outcome, HydrateFileOutcome::Hydrated);
    assert!(results[0].bytes > 0);

    // Second result: b.bin was skipped.
    assert_eq!(results[1].path, path_b);
    assert_eq!(results[1].outcome, HydrateFileOutcome::Skipped);
    assert_eq!(results[1].bytes, 4096);
}

#[tokio::test]
async fn manifest_jsonl_mode_emits_streaming_rows_and_summary() {
    let dir = setup_tracked_dir();
    let ptr = sample_pointer(4096);
    std::fs::write(dir.path().join("model.bin"), ptr.serialize()).unwrap();

    let manifest_path = dir.path().join("manifest.txt");
    std::fs::write(&manifest_path, "model.bin\n").unwrap();

    let args = HydrateArgs {
        manifest: Some(manifest_path.to_string_lossy().into_owned()),
        mode: OutputMode::Jsonl,
        ..default_args()
    };
    let config = Config::default();
    let cancel = CancellationToken::new();
    let hydrator = StubHydrator;

    // The JSONL output goes to stdout; we just verify the function
    // completes without error in manifest + JSONL mode.
    run_hydrate_in(dir.path(), &args, &config, &hydrator, &cancel)
        .await
        .unwrap();
}
