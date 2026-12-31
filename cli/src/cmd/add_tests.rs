use super::*;
use crab_staging::StagingArea;
use crab_staging::push_plan::prepared_xorb_path;
use crab_xet::hash::compute_data_hash;

static CWD_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct CurrentDirGuard {
    original: PathBuf,
}

impl CurrentDirGuard {
    fn enter(path: &Path) -> Self {
        let original = std::env::current_dir().unwrap();
        std::env::set_current_dir(path).unwrap();
        Self { original }
    }
}

impl Drop for CurrentDirGuard {
    fn drop(&mut self) {
        std::env::set_current_dir(&self.original).unwrap();
    }
}

fn staged_entry(abs_path: PathBuf, file_hash: [u8; 32], size: u64) -> StagedEntry {
    let index_stat = crate::cmd::stream_stage::VerifiedIndexStat::from_path_no_follow(&abs_path);
    let recipe_chunks = if size == 0 {
        Vec::new()
    } else {
        vec![(MerkleHash::from(file_hash), size)]
    };
    let recipe = crab_staging::recipe::FileRecipe::from_staged_chunks(
        crab_staging::recipe::ChunkingPolicyId::XetGearV1_64KiB,
        MerkleHash::from(file_hash),
        size,
        &recipe_chunks,
    )
    .unwrap();
    StagedEntry {
        batch_id: None,
        abs_path,
        file_hash,
        size,
        recipe,
        prepared_xorbs: Vec::new(),
        index_stat,
    }
}

fn init_git_repo(path: &Path) -> bool {
    std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(path)
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

fn make_file_mtime_old(path: &Path) {
    let old = filetime::FileTime::from_unix_time(1_700_000_000, 0);
    filetime::set_file_mtime(path, old).unwrap();
}

async fn stage_publication_recipe(
    staging: &StagingArea,
    rel_path: &Path,
    data: &[u8],
) -> (crab_staging::StagingBatchId, MerkleHash) {
    let file_hash = MerkleHash::from(*blake3::hash(data).as_bytes());
    let chunk_hash = compute_data_hash(data);
    staging
        .pre_register_file(&file_hash, data.len() as u64)
        .unwrap();
    staging
        .stage_chunks_batch(&[(&chunk_hash, data)], &file_hash, 0)
        .await
        .unwrap();
    staging.flush_pending().await.unwrap();
    let recipe = crab_staging::recipe::FileRecipe::from_staged_chunks(
        crab_staging::recipe::ChunkingPolicyId::XetGearV1_64KiB,
        file_hash,
        data.len() as u64,
        &[(chunk_hash, data.len() as u64)],
    )
    .unwrap();
    let batch_id = staging.create_batch().unwrap();
    staging
        .record_verified_recipe_lease(&batch_id, rel_path, &recipe)
        .unwrap();
    (batch_id, file_hash)
}

fn publication_index_entry(repo: &Path, rel_path: &Path, payload: &[u8]) -> GitIndexEntry {
    let abs_path = repo.join(rel_path);
    std::fs::write(&abs_path, payload).unwrap();
    make_file_mtime_old(&abs_path);
    GitIndexEntry {
        abs_path: abs_path.clone(),
        mode: gix_index::entry::Mode::FILE,
        sha: write_pointer_blob(repo, payload).unwrap(),
        index_stat: crate::cmd::stream_stage::VerifiedIndexStat::from_path_no_follow(&abs_path)
            .unwrap(),
    }
}

fn read_test_index(repo: &Path) -> gix_index::File {
    use gix_index::{File, decode};

    let index_path = crate::git::worktree::WorktreeContext::resolve_from_path(repo)
        .unwrap()
        .index_path();
    File::at_or_default(
        &index_path,
        gix_hash::Kind::Sha1,
        false,
        decode::Options::default(),
    )
    .unwrap()
}

#[test]
#[cfg(not(feature = "gix-pathmatch"))]
fn matches_any_tracked_extension_wildcard() {
    let patterns = vec!["*.bin".to_owned()];
    assert!(matches_any_tracked_legacy(
        Path::new("model.bin"),
        &patterns
    ));
    assert!(!matches_any_tracked_legacy(
        Path::new("model.txt"),
        &patterns
    ));
}

#[test]
#[cfg(not(feature = "gix-pathmatch"))]
fn matches_any_tracked_catch_all() {
    let patterns = vec!["**/*".to_owned()];
    assert!(matches_any_tracked_legacy(
        Path::new("anything.xyz"),
        &patterns
    ));
}

#[test]
#[cfg(not(feature = "gix-pathmatch"))]
fn matches_any_tracked_exact_match() {
    let patterns = vec!["model.bin".to_owned()];
    assert!(matches_any_tracked_legacy(
        Path::new("model.bin"),
        &patterns
    ));
    assert!(!matches_any_tracked_legacy(
        Path::new("other.bin"),
        &patterns
    ));
}

#[test]
#[cfg(not(feature = "gix-pathmatch"))]
fn parse_gitattributes_extracts_crab_patterns() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(".gitattributes"),
        "*.bin filter=crab diff=crab merge=crab -text\n\
             *.txt text\n\
             *.safetensors filter=crab diff=crab merge=crab -text\n",
    )
    .unwrap();

    let globs = parse_gitattributes_globs_legacy(dir.path()).unwrap();
    assert_eq!(globs, vec!["*.bin", "*.safetensors"]);
}

#[test]
#[cfg(not(feature = "gix-pathmatch"))]
fn parse_gitattributes_returns_empty_when_missing() {
    let dir = tempfile::tempdir().unwrap();
    let globs = parse_gitattributes_globs_legacy(dir.path()).unwrap();
    assert!(globs.is_empty());
}

// Coverage under gix-pathmatch: classifier detects the same shapes
// the legacy helpers do. Full cross-site coverage lives in
// `tests/pathmatch_cross_site_parity.rs`.
#[test]
#[cfg(feature = "gix-pathmatch")]
fn classifier_detects_crab_tracked_extension() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(".gitattributes"), "*.bin filter=crab\n").unwrap();
    let cls = TrackedClassifier::open(dir.path()).unwrap();
    assert!(!cls.is_empty());
    assert!(cls.is_tracked(Path::new("model.bin")));
    assert!(!cls.is_tracked(Path::new("model.txt")));
}

#[test]
fn classifier_matches_root_pathspec_for_nested_file() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(".gitattributes"),
        "qualification/*.bin filter=crab\n",
    )
    .unwrap();
    let cls = TrackedClassifier::open(dir.path()).unwrap();

    assert!(cls.is_tracked(Path::new("qualification/model.bin")));
    assert!(!cls.is_tracked(Path::new("other/model.bin")));
}

#[test]
fn literal_path_candidates_avoid_repository_walk() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("models")).unwrap();
    std::fs::create_dir_all(dir.path().join("other")).unwrap();
    std::fs::write(dir.path().join(".gitattributes"), "*.bin filter=crab\n").unwrap();
    std::fs::write(dir.path().join("models/a.bin"), b"model").unwrap();
    std::fs::write(dir.path().join("other/a.bin"), b"other").unwrap();

    let classifier = TrackedClassifier::open(dir.path()).unwrap();
    let filter = build_filter(&["models/a.bin".to_owned()], &[]).unwrap();
    let candidates = collect_candidates(
        dir.path(),
        &classifier,
        &filter,
        &["models/a.bin".to_owned()],
        &CancellationToken::new(),
    )
    .unwrap();

    assert_eq!(candidates, vec![(dir.path().join("models/a.bin"), 5)]);
}

#[test]
#[cfg(unix)]
fn literal_candidates_skip_symlink_ancestors() {
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::create_dir(outside.path().join("models")).unwrap();
    std::fs::write(outside.path().join("models/a.bin"), b"outside").unwrap();
    std::fs::write(dir.path().join(".gitattributes"), "*.bin filter=crab\n").unwrap();
    std::os::unix::fs::symlink(outside.path(), dir.path().join("linked")).unwrap();
    let classifier = TrackedClassifier::open(dir.path()).unwrap();
    for selector in ["linked/models/a.bin", "linked/models"] {
        let patterns = vec![selector.to_owned()];
        let filter = build_filter(&patterns, &[]).unwrap();
        assert!(
            collect_candidates(
                dir.path(),
                &classifier,
                &filter,
                &patterns,
                &CancellationToken::new()
            )
            .unwrap()
            .is_empty(),
            "{selector} followed a symlink ancestor"
        );
    }
}

#[test]
fn literal_path_detection_rejects_ambiguous_selectors() {
    assert!(is_literal_path("models/a.bin"));
    assert!(!is_literal_path("a.bin"));
    assert!(!is_literal_path("models/*.bin"));
    assert!(literal_relative_path("./models/a.bin").is_some());
    assert!(literal_relative_path("../outside.bin").is_none());
    assert!(literal_relative_path("/outside.bin").is_none());
}

#[test]
#[cfg(feature = "gix-pathmatch")]
fn classifier_is_empty_without_crab_filter_patterns() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(".gitattributes"), "*.txt text\n").unwrap();
    let cls = TrackedClassifier::open(dir.path()).unwrap();

    assert!(cls.is_empty());
}

#[test]
#[cfg(feature = "gix-pathmatch")]
fn classifier_is_not_empty_for_nested_crab_filter_patterns() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("models")).unwrap();
    std::fs::write(
        dir.path().join("models").join(".gitattributes"),
        "*.bin filter=crab\n",
    )
    .unwrap();
    let cls = TrackedClassifier::open(dir.path()).unwrap();

    assert!(!cls.is_empty());
    assert!(cls.is_tracked(Path::new("models/model.bin")));
}

fn progress_with_file(name: &str, total_bytes: u64) -> (AddProgress, Arc<AddFileProgress>) {
    let progress = AddProgress::new(vec![AddFileProgressSpec {
        name: name.to_owned(),
        total_bytes,
    }]);
    let file = progress.file_progress(0).unwrap();
    (progress, file)
}

#[test]
fn progress_line_starts_chunking_after_streaming_counter_finishes() {
    let (progress, file) = progress_with_file("model.safetensors", 100);
    file.set_state(AddFileState::Running);
    file.bytes_done.store(100, Relaxed);
    file.chunks_done.store(42, Relaxed);

    let line = progress.render_lines(false, 120).remove(0);

    assert!(line.starts_with("Adding:"));
    assert!(line.contains(" 50.0%"));
    assert!(line.contains("##########----------"));
    assert!(line.contains("chunking 0.0%"));
    assert!(line.contains("42 chunks model.safetensors"));
    assert!(!line.contains("100.0%"));
}

#[test]
fn progress_line_advances_during_chunking_pass() {
    let (progress, file) = progress_with_file("model.safetensors", 100);
    file.set_state(AddFileState::Running);
    file.bytes_done.store(100, Relaxed);
    file.chunk_bytes_done.store(40, Relaxed);
    file.chunks_done.store(42, Relaxed);

    let line = progress.render_lines(false, 120).remove(0);

    assert!(line.starts_with("Adding:"));
    assert!(line.contains(" 70.0%"));
    assert!(line.contains("##############------"));
    assert!(line.contains("chunking 40.0%"));
    assert!(line.contains("42 chunks model.safetensors"));
}

#[test]
fn progress_line_fits_single_terminal_row() {
    let total = 4 * 1024 * 1024 * 1024;
    let (progress, file) = progress_with_file("model.safetensors", total);
    file.set_state(AddFileState::Running);
    file.bytes_done.store(total, Relaxed);
    file.chunk_bytes_done.store(total / 2, Relaxed);
    file.chunks_done.store(13_451, Relaxed);

    let line = progress.render_lines(false, 80).remove(0);

    assert!(visible_width(&line) <= 80, "{line}");
    assert!(!line.contains('\n'));
}

#[test]
fn progress_line_keeps_streaming_bar_incomplete_before_bytes_finish() {
    let (progress, file) = progress_with_file("model.bin", 1000);
    file.set_state(AddFileState::Running);
    file.bytes_done.store(990, Relaxed);

    let line = progress.render_lines(false, 120).remove(0);

    assert!(line.starts_with("Adding:"));
    assert!(line.contains(" 49.5%"));
    assert!(line.contains("##########----------"));
    assert!(line.contains("streaming 99.0%"));
}

#[test]
fn progress_line_reaches_complete_after_file_finishes() {
    let (progress, file) = progress_with_file("model.bin", 100);
    file.bytes_done.store(100, Relaxed);
    file.chunk_bytes_done.store(100, Relaxed);
    file.set_state(AddFileState::Done);
    progress.files_done.store(1, Relaxed);

    let line = progress.render_lines(false, 120).remove(0);

    assert!(line.starts_with("Added:"));
    assert!(line.contains("100.0%"));
    assert!(line.contains("####################"));
}

#[test]
fn progress_line_keeps_indexing_bar_incomplete_until_all_files_finish() {
    let progress = AddProgress::new(
        (0..100)
            .map(|i| AddFileProgressSpec {
                name: format!("model-{i}.bin"),
                total_bytes: 10,
            })
            .collect(),
    );
    progress.set_phase(AddPhase::Indexing);
    progress.files_done.store(99, Relaxed);

    let line = progress.render_lines(false, 120).remove(0);

    assert!(line.starts_with("Indexing:"));
    assert!(line.contains(" 99.0%"));
    assert!(line.contains("###################-"));
    assert!(line.contains("(99/100)"));
}

#[test]
fn progress_line_reports_push_plan_phase() {
    let progress = AddProgress::new(
        (0..4)
            .map(|i| AddFileProgressSpec {
                name: format!("model-{i}.bin"),
                total_bytes: 10,
            })
            .collect(),
    );
    progress.set_phase(AddPhase::Planning);
    progress.update_plan_summary(&crab_staging::push_plan::AddPushPlanSummary {
        files: 2,
        chunks: 128,
        remote_lookup: true,
        existing_candidates: 8,
        prepared_cache_xorbs: 3,
        prepared_xorbs: 5,
        prepared_bytes: 4096,
        ..Default::default()
    });

    let line = progress.render_lines(false, 160).remove(0);

    assert!(line.starts_with("Planning:"));
    assert!(line.contains(" 50.0%"));
    assert!(line.contains("(2/4)"));
    assert!(line.contains("128 chunks"));
    assert!(line.contains("5 xorbs"));
    assert!(line.contains("cache 3"));
    assert!(line.contains("remote on, 8 hits"));
}

#[test]
fn failed_add_does_not_publish_partial_git_index() {
    let args = AddArgs {
        patterns: vec!["*.bin".to_owned()],
        jobs: 2,
        dry_run: false,
        skip_git_add: false,
        mode: OutputMode::Text,
    };
    let summary = AddSummary {
        files_staged: 1,
        files_skipped: 0,
        files_failed: 1,
        chunks_staged: 4,
        bytes_processed: 1024,
        staging_duration_ms: 0,
        planning_duration_ms: 0,
        flushing_duration_ms: 0,
        indexing_duration_ms: 0,
        duration_ms: 0,
        ..AddSummary::default()
    };

    assert!(!should_publish_git_index(&args, &summary, 1));
}

#[test]
fn failed_add_summary_drops_rolled_back_entries() {
    let mut summary = AddSummary {
        files_staged: 1,
        files_skipped: 0,
        files_failed: 1,
        chunks_staged: 4,
        bytes_processed: 1024,
        staging_duration_ms: 0,
        planning_duration_ms: 0,
        flushing_duration_ms: 0,
        indexing_duration_ms: 0,
        duration_ms: 0,
        ..AddSummary::default()
    };
    let mut entries = vec![staged_entry(PathBuf::from("model.bin"), [7; 32], 1024)];

    clear_rolled_back_summary(&mut summary, &mut entries);

    assert_eq!(summary.files_staged, 0);
    assert_eq!(summary.files_failed, 1);
    assert_eq!(summary.chunks_staged, 0);
    assert_eq!(summary.bytes_processed, 0);
    assert!(entries.is_empty());
}

#[tokio::test]
async fn stream_prepared_plan_writer_writes_verified_push_plan() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("model.bin");
    std::fs::write(&path, vec![0xAB; 2 * 1024 * 1024]).unwrap();
    let staging = StagingArea::open(dir.path().join(".crab/staging"))
        .await
        .unwrap();

    let result = crate::cmd::stream_stage::stage_file_streaming(
        &path,
        dir.path(),
        &staging,
        crate::cmd::stream_stage::StreamStageProgress {
            xorb_builder: Some(crate::cmd::stream_stage::StreamStageXorbBuilder::new(
                1,
                XorbBuilder::new,
            )),
            ..crate::cmd::stream_stage::StreamStageProgress::default()
        },
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    let batch_id = result.batch_id.clone();
    let entries = vec![StagedEntry {
        batch_id: Some(batch_id.clone()),
        abs_path: result.abs_path,
        file_hash: result.file_hash,
        size: result.size,
        recipe: result.recipe,
        prepared_xorbs: result.prepared_xorbs,
        index_stat: result.index_stat,
    }];

    assert!(can_use_stream_prepared_plans(&entries));
    let mut progress_calls = 0_u64;
    let summary =
        write_stream_prepared_push_plans(&staging, &entries, &mut |_| progress_calls += 1)
            .await
            .unwrap();
    staging.mark_batch_published(&batch_id).unwrap();
    let file_hash = MerkleHash::from(entries[0].file_hash);
    let plan = staging
        .load_file_push_plan(&file_hash)
        .await
        .unwrap()
        .unwrap();

    assert_eq!(summary.files, 1);
    assert_eq!(summary.chunks, entries[0].recipe.chunk_count());
    assert_eq!(
        summary.prepared_xorbs,
        entries[0].prepared_xorbs.len() as u64
    );
    assert_eq!(progress_calls, 1);
    assert!(plan.staged_chunk_sequence_verified);
    assert_eq!(plan.prepared_xorbs.len(), entries[0].prepared_xorbs.len());
    let planned_chunks: std::collections::HashSet<_> = plan
        .prepared_xorbs
        .iter()
        .flat_map(|xorb| xorb.placements.iter())
        .map(|placement| {
            (
                MerkleHash::from_hex(&placement.chunk_hash).unwrap(),
                u64::from(placement.uncompressed_size),
            )
        })
        .collect();
    let recipe_chunks = staging
        .chunks_for_file_with_sizes(&file_hash)
        .unwrap()
        .into_iter()
        .collect::<std::collections::HashSet<_>>();
    assert_eq!(planned_chunks, recipe_chunks);
    assert_eq!(plan.chunk_count, entries[0].recipe.chunk_count());
    assert_eq!(
        plan.sequence_hash().unwrap(),
        entries[0].recipe.sequence_hash()
    );
    for prepared in &entries[0].prepared_xorbs {
        assert!(prepared_xorb_path(staging.root(), &prepared.hash).exists());
        assert!(
            !prepared.payload_path.exists(),
            "stream-prepared temp file should be moved into push-plan cache"
        );
    }
}

#[test]
fn successful_add_publishes_git_index_when_enabled() {
    let args = AddArgs {
        patterns: vec!["*.bin".to_owned()],
        jobs: 2,
        dry_run: false,
        skip_git_add: false,
        mode: OutputMode::Text,
    };
    let summary = AddSummary {
        files_staged: 1,
        files_skipped: 0,
        files_failed: 0,
        chunks_staged: 4,
        bytes_processed: 1024,
        staging_duration_ms: 0,
        planning_duration_ms: 0,
        flushing_duration_ms: 0,
        indexing_duration_ms: 0,
        duration_ms: 0,
        ..AddSummary::default()
    };

    assert!(should_publish_git_index(&args, &summary, 1));
}

#[test]
fn add_jobs_zero_clamps_to_single_worker() {
    assert_eq!(effective_add_jobs(0), 1);
    assert_eq!(effective_add_jobs(4), 4);
}

#[test]
fn stream_prepared_xorbs_allow_single_small_file() {
    assert!(stream_prepared_xorbs_are_efficient([1024], 16 * 1024));
}

#[test]
fn stream_prepared_xorbs_skip_multi_file_tiny_xorbs() {
    assert!(!stream_prepared_xorbs_are_efficient(
        [1024, 32 * 1024],
        16 * 1024
    ));
}

#[test]
fn stream_prepared_xorbs_allow_multi_file_full_xorbs() {
    assert!(stream_prepared_xorbs_are_efficient(
        [16 * 1024, 32 * 1024],
        16 * 1024
    ));
}

#[test]
fn add_execution_plans_use_direct_xorb_authority_for_crab_remote() {
    let _cwd_guard = CWD_LOCK.lock().unwrap();
    let _git_env = crate::test::git_repo::CleanGitEnvGuard::new();
    let dir = tempfile::tempdir().unwrap();
    if !init_git_repo(dir.path()) {
        eprintln!("SKIP: git init failed");
        return;
    }
    let remote = std::process::Command::new("git")
        .args(["remote", "add", "origin", "crab://bucket/repo"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(remote.success());
    let _dir_guard = CurrentDirGuard::enter(dir.path());

    let candidates = vec![(PathBuf::from("model.bin"), 64 * 1024 * 1024)];
    let plans = add_execution_plans(&candidates, 64 * 1024 * 1024);

    assert!(plans.stream_xorb_plan.is_some());
}

#[test]
fn add_execution_plans_defer_tiny_files_to_push() {
    let _cwd_guard = CWD_LOCK.lock().unwrap();
    let _git_env = crate::test::git_repo::CleanGitEnvGuard::new();
    let dir = tempfile::tempdir().unwrap();
    if !init_git_repo(dir.path()) {
        eprintln!("SKIP: git init failed");
        return;
    }
    let remote = std::process::Command::new("git")
        .args(["remote", "add", "origin", "crab://bucket/repo"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(remote.success());
    let _dir_guard = CurrentDirGuard::enter(dir.path());

    let candidates = vec![
        (PathBuf::from("first.bin"), 512),
        (PathBuf::from("second.bin"), 512),
    ];
    let plans = add_execution_plans(&candidates, 1024);

    assert!(plans.stream_xorb_plan.is_none());
}

#[tokio::test]
async fn duplicate_hint_miss_preserves_prepared_authority_without_segment_copy() {
    let dir = tempfile::tempdir().unwrap();
    let names = ["first.bin", "edited.bin", "copied.bin"];
    let paths = names.map(|name| dir.path().join(name));
    let original = (0..4 * 1024 * 1024_u32)
        .map(|index| (index.wrapping_mul(2_654_435_761) >> 13) as u8)
        .collect::<Vec<_>>();
    let mut edited = original.clone();
    // Outside the head, middle and tail samples, but inside the full hash.
    edited[11 * 1024 * 1024 / 4] ^= 1;
    let contents = [&original, &edited, &original];
    for (path, bytes) in paths.iter().zip(contents) {
        std::fs::write(path, bytes).unwrap();
    }
    std::fs::create_dir(dir.path().join(".crab")).unwrap();
    std::fs::write(
        dir.path().join(crate::core::config::REPO_CONFIG_REL),
        "[push]\nmin_xorb_size = 1048576\nxorb_target_size = 4194304\nmax_xorb_size = 8388608\n",
    )
    .unwrap();
    let candidates = paths
        .iter()
        .map(|path| (path.clone(), original.len() as u64))
        .collect::<Vec<_>>();
    let mut plans = {
        let _cwd_guard = CWD_LOCK.lock().unwrap();
        let _git_env = crate::test::git_repo::CleanGitEnvGuard::new();
        assert!(init_git_repo(dir.path()));
        let _dir_guard = CurrentDirGuard::enter(dir.path());
        assert_eq!(
            crate::core::config::Config::resolve_local()
                .unwrap()
                .min_xorb_size,
            1024 * 1024
        );
        add_execution_plans(&candidates, 3 * original.len() as u64)
    };
    for path in &paths[1..] {
        assert_eq!(
            plans.duplicate_plan.representative_for(path),
            Some(paths[0].as_path())
        );
    }
    let staging_root = dir.path().join(".crab/staging");
    let staging = StagingArea::open(staging_root.clone()).await.unwrap();
    let plan = plans.stream_xorb_plan.as_mut().unwrap();
    plan.bind_preparation(staging.create_add_preparation().unwrap());
    let progress = Arc::new(AddProgress::new(
        names
            .iter()
            .map(|name| AddFileProgressSpec {
                name: (*name).to_owned(),
                total_bytes: original.len() as u64,
            })
            .collect(),
    ));
    let cancel = CancellationToken::new();
    let representative = process_file(
        &paths[0],
        dir.path(),
        &staging,
        &progress,
        &progress.file_progress(0).unwrap(),
        plan.builder_for(&paths[0]),
        None,
        &cancel,
    )
    .await
    .unwrap();

    let mut results = vec![representative];
    for index in 1..paths.len() {
        let reusable = ReusableStagedFile {
            file_hash: results[0].file_hash,
            size: results[0].size,
            recipe: results[0].recipe.clone(),
        };
        let result = process_duplicate_candidate(
            &paths[index],
            dir.path(),
            &staging,
            &progress,
            &progress.file_progress(index).unwrap(),
            Some(reusable),
            plan.builder_for(&paths[index]),
            None,
            &cancel,
        )
        .await
        .unwrap();
        results.push(result);
    }
    staging
        .finalize_add_preparation(plan.preparation_id().unwrap())
        .unwrap();
    staging.close().await.unwrap();
    let reopened = StagingAreaReadOnly::open(staging_root.clone())
        .await
        .unwrap();
    for (result, expected) in results.iter().zip(contents) {
        assert_eq!(result.file_hash, *blake3::hash(expected).as_bytes());
        // Add has not published its Git index yet. Read the explicit sealed
        // recipe, including repeated occurrences, rather than a visible file.
        let mut restored = Vec::new();
        let mut next = 0;
        while next < result.recipe.chunk_count() {
            let page = reopened.recipe_page(&result.recipe, next).unwrap();
            assert!(!page.chunks.is_empty());
            next = page.next_occurrence();
            for chunk in page.chunks {
                restored.extend_from_slice(
                    &reopened
                        .get_chunk(&chunk.chunk_hash)
                        .await
                        .unwrap()
                        .unwrap(),
                );
            }
        }
        assert_eq!(restored.as_slice(), expected.as_slice());
    }
    assert_eq!(
        std::fs::metadata(staging_root.join("segments/current.seg"))
            .unwrap()
            .len(),
        0,
        "a false duplicate hint must not disable direct prepared staging"
    );
}

#[test]
fn duplicate_reuse_plan_serializes_candidates_at_stream_threshold() {
    let fingerprint = CandidateFingerprint {
        size: 16 * 1024 * 1024,
        head_hash: [1; 32],
        middle_hash: [2; 32],
        tail_hash: [3; 32],
    };
    let first = PathBuf::from("first.bin");
    let second = PathBuf::from("second.bin");
    let plan = duplicate_reuse_plan_from_fingerprints(&[
        CandidateFingerprintRecord {
            path: first.clone(),
            fingerprint: fingerprint.clone(),
        },
        CandidateFingerprintRecord {
            path: second.clone(),
            fingerprint,
        },
    ]);

    assert_eq!(plan.representative_for(&second), Some(first.as_path()));
}

#[tokio::test]
async fn stream_prepared_plan_writer_reuses_duplicate_file_hash_plan() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("model.bin");
    std::fs::write(&path, vec![0xAB; 2 * 1024 * 1024]).unwrap();
    let staging = StagingArea::open(dir.path().join(".crab/staging"))
        .await
        .unwrap();

    let result = crate::cmd::stream_stage::stage_file_streaming(
        &path,
        dir.path(),
        &staging,
        crate::cmd::stream_stage::StreamStageProgress {
            xorb_builder: Some(crate::cmd::stream_stage::StreamStageXorbBuilder::new(
                1,
                XorbBuilder::new,
            )),
            ..crate::cmd::stream_stage::StreamStageProgress::default()
        },
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    let duplicate = StagedEntry {
        batch_id: None,
        abs_path: path.with_file_name("duplicate.bin"),
        file_hash: result.file_hash,
        size: result.size,
        recipe: result.recipe.clone(),
        prepared_xorbs: Vec::new(),
        index_stat: result.index_stat,
    };
    let entries = vec![
        StagedEntry {
            batch_id: None,
            abs_path: result.abs_path,
            file_hash: result.file_hash,
            size: result.size,
            recipe: result.recipe,
            prepared_xorbs: result.prepared_xorbs,
            index_stat: result.index_stat,
        },
        duplicate,
    ];

    assert!(can_use_stream_prepared_plans(&entries));
    let mut progress_calls = 0_u64;
    let summary =
        write_stream_prepared_push_plans(&staging, &entries, &mut |_| progress_calls += 1)
            .await
            .unwrap();

    assert_eq!(summary.files, 2);
    assert_eq!(progress_calls, 1);
}

#[test]
fn progress_lines_render_running_files_separately() {
    let progress = AddProgress::new(vec![
        AddFileProgressSpec {
            name: "a.bin".to_owned(),
            total_bytes: 64 * 1024 * 1024,
        },
        AddFileProgressSpec {
            name: "b.bin".to_owned(),
            total_bytes: 64 * 1024 * 1024,
        },
        AddFileProgressSpec {
            name: "queued.bin".to_owned(),
            total_bytes: 64 * 1024 * 1024,
        },
    ]);
    let first = progress.file_progress(0).unwrap();
    let second = progress.file_progress(1).unwrap();
    first.set_state(AddFileState::Running);
    first.bytes_done.store(64 * 1024 * 1024, Relaxed);
    first.chunks_done.store(512, Relaxed);
    second.set_state(AddFileState::Running);
    second.bytes_done.store(64 * 1024 * 1024, Relaxed);
    second.chunks_done.store(512, Relaxed);

    let lines = progress.render_lines(false, 80);

    assert_eq!(lines.len(), 2);
    assert!(lines[0].contains("a.bin"));
    assert!(lines[1].contains("b.bin"));
    assert!(!lines.iter().any(|line| line.contains("queued.bin")));
    assert!(lines.iter().all(|line| visible_width(line) <= 80));
}

#[test]
#[cfg(unix)]
fn direct_index_writer_preserves_executable_mode() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let init = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    if !init.success() {
        eprintln!("SKIP: git init failed");
        return;
    }
    let _ = std::process::Command::new("git")
        .args(["config", "core.filemode", "true"])
        .current_dir(dir.path())
        .status();

    let path = dir.path().join("model.bin");
    std::fs::write(&path, b"model payload").unwrap();
    let mut perms = std::fs::metadata(&path).unwrap().permissions();
    perms.set_mode(perms.mode() | 0o111);
    std::fs::set_permissions(&path, perms).unwrap();

    let shard_hints = crate::cache::ShardHintCache::new();
    write_pointers_to_git_index(
        &[staged_entry(path, [7_u8; 32], 13)],
        dir.path(),
        &shard_hints,
        || {},
    )
    .unwrap();

    let ls_files = std::process::Command::new("git")
        .args(["ls-files", "-s", "model.bin"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        ls_files.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&ls_files.stderr)
    );
    let stdout = String::from_utf8_lossy(&ls_files.stdout);
    assert!(
        stdout.starts_with("100755 "),
        "expected executable index mode, got {stdout:?}"
    );
}

#[test]
#[cfg(unix)]
fn direct_index_writer_preserves_literal_path_bytes() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    let dir = tempfile::tempdir().unwrap();
    let init = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    if !init.success() {
        eprintln!("SKIP: git init failed");
        return;
    }

    let raw_name = b"model,one\nnext.bin".to_vec();
    let path = dir.path().join(OsString::from_vec(raw_name.clone()));
    std::fs::write(&path, b"model payload").unwrap();

    let shard_hints = crate::cache::ShardHintCache::new();
    write_pointers_to_git_index(
        &[staged_entry(path, [8_u8; 32], 13)],
        dir.path(),
        &shard_hints,
        || {},
    )
    .unwrap();

    let ls_files = std::process::Command::new("git")
        .args(["ls-files", "-z"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        ls_files.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&ls_files.stderr)
    );
    assert_eq!(
        ls_files.stdout,
        [raw_name.as_slice(), b"\0"].concat(),
        "index path bytes must match the worktree path"
    );
}

#[test]
fn direct_index_writer_preserves_update_completed_before_index_lock() {
    let dir = tempfile::tempdir().unwrap();
    if !init_git_repo(dir.path()) {
        eprintln!("SKIP: git init failed");
        return;
    }
    let selected = dir.path().join("selected.bin");
    let unrelated = dir.path().join("unrelated.txt");
    std::fs::write(&selected, b"selected payload").unwrap();
    std::fs::write(&unrelated, b"unrelated payload").unwrap();

    let shard_hints = crate::cache::ShardHintCache::new();
    write_pointers_to_git_index(
        &[staged_entry(selected, [42_u8; 32], 16)],
        dir.path(),
        &shard_hints,
        || {
            let status = std::process::Command::new("git")
                .args(["add", "--", "unrelated.txt"])
                .current_dir(dir.path())
                .status()
                .unwrap();
            assert!(status.success());
        },
    )
    .unwrap();

    let output = std::process::Command::new("git")
        .args(["ls-files", "-z"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        output.stdout, b"selected.bin\0unrelated.txt\0",
        "lock-owned reread must preserve the unrelated index update"
    );
}

#[test]
fn direct_index_writer_stages_only_generated_tracking_rule() {
    let dir = tempfile::tempdir().unwrap();
    if !init_git_repo(dir.path()) {
        eprintln!("SKIP: git init failed");
        return;
    }

    let attributes = dir.path().join(".gitattributes");
    std::fs::write(&attributes, "# staged\n").unwrap();
    let status = std::process::Command::new("git")
        .args(["add", "--", ".gitattributes"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    std::fs::write(&attributes, "# staged\n# unstaged\n").unwrap();
    crate::cmd::track::run_track_in("*.bin", dir.path()).unwrap();

    let path = dir.path().join("model.bin");
    let payload = b"model payload";
    std::fs::write(&path, payload).unwrap();
    let staged = staged_entry(
        path,
        *blake3::hash(payload).as_bytes(),
        payload.len() as u64,
    );
    write_pointers_and_tracking_to_git_index(
        &[IndexPublicationEntry::from(&staged)],
        dir.path(),
        &crate::cache::ShardHintCache::new(),
        &["*.bin".to_owned()],
        |_, _| Ok(()),
        || {},
    )
    .unwrap();

    let indexed = std::process::Command::new("git")
        .args(["show", ":.gitattributes"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(indexed.status.success());
    assert_eq!(
        String::from_utf8_lossy(&indexed.stdout),
        "# staged\n*.bin filter=crab diff=crab merge=crab -text\n"
    );
    assert_eq!(
        std::fs::read_to_string(attributes).unwrap(),
        "# staged\n# unstaged\n*.bin filter=crab diff=crab merge=crab -text\n"
    );
}

#[test]
fn direct_index_writer_replaces_multiple_entries_without_duplicates() {
    let dir = tempfile::tempdir().unwrap();
    if !init_git_repo(dir.path()) {
        eprintln!("SKIP: git init failed");
        return;
    }

    let mut entries = Vec::new();
    for index in 0_u8..5 {
        let path = dir.path().join(format!("model-{index}.bin"));
        let payload = vec![index; usize::from(index) + 1];
        std::fs::write(&path, &payload).unwrap();
        entries.push(staged_entry(
            path,
            *blake3::hash(&payload).as_bytes(),
            payload.len() as u64,
        ));
    }
    let initial = std::process::Command::new("git")
        .args([
            "add",
            "--",
            "model-0.bin",
            "model-1.bin",
            "model-2.bin",
            "model-3.bin",
            "model-4.bin",
        ])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(initial.success());

    write_pointers_to_git_index(
        &entries,
        dir.path(),
        &crate::cache::ShardHintCache::new(),
        || {},
    )
    .unwrap();

    let output = std::process::Command::new("git")
        .args(["ls-files", "--stage", "-z"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        output.stdout.iter().filter(|byte| **byte == 0).count(),
        entries.len(),
        "each selected path must have exactly one stage-0 index entry"
    );
}

#[test]
#[cfg(unix)]
fn git_index_path_bstring_preserves_non_utf8_bytes() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    let raw_name = b"model-\xFF.bin".to_vec();
    let path = PathBuf::from(OsString::from_vec(raw_name.clone()));
    let bstring = git_index_path_bstring(&path);
    let got: &[u8] = bstring.as_ref();

    assert_eq!(got, raw_name.as_slice());
}

#[test]
fn native_pointer_blob_writer_creates_git_readable_blob() {
    let dir = tempfile::tempdir().unwrap();
    if !init_git_repo(dir.path()) {
        eprintln!("SKIP: git init failed");
        return;
    }

    let payload = b"version https://crab.build/spec/v1\n";
    let oid = write_pointer_blob(dir.path(), payload).unwrap();

    let kind = std::process::Command::new("git")
        .args(["cat-file", "-t", &oid])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        kind.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&kind.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&kind.stdout).trim(), "blob");

    let data = std::process::Command::new("git")
        .args(["cat-file", "-p", &oid])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        data.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&data.stderr)
    );
    assert_eq!(data.stdout, payload);
}

#[test]
#[cfg(unix)]
fn direct_index_writer_populates_stat_cache_for_non_utf8_path() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    let dir = tempfile::tempdir().unwrap();
    if !init_git_repo(dir.path()) {
        eprintln!("SKIP: git init failed");
        return;
    }

    let raw_name = b"model-\xFF.bin".to_vec();
    let path = dir.path().join(OsString::from_vec(raw_name.clone()));
    if let Err(err) = std::fs::write(&path, b"model payload") {
        eprintln!("SKIP: filesystem rejected non-UTF-8 path: {err}");
        return;
    }

    let shard_hints = crate::cache::ShardHintCache::new();
    write_pointers_to_git_index(
        &[staged_entry(path, [9_u8; 32], 13)],
        dir.path(),
        &shard_hints,
        || {},
    )
    .unwrap();

    let status = std::process::Command::new("git")
        .args(["status", "--porcelain", "-z"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        status.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&status.stderr)
    );
    assert_eq!(
        status.stdout,
        [b"A  ".as_slice(), raw_name.as_slice(), b"\0"].concat(),
        "stat cache must avoid an unstaged change for literal path bytes"
    );
}

#[tokio::test]
async fn clean_index_filter_skips_non_racy_crab_pointer_entry() {
    let dir = tempfile::tempdir().unwrap();
    if !init_git_repo(dir.path()) {
        eprintln!("SKIP: git init failed");
        return;
    }

    let path = dir.path().join("model.bin");
    let payload = b"model payload";
    std::fs::write(&path, payload).unwrap();
    make_file_mtime_old(&path);

    let shard_hints = crate::cache::ShardHintCache::new();
    write_pointers_to_git_index(
        &[staged_entry(
            path.clone(),
            *blake3::hash(payload).as_bytes(),
            payload.len() as u64,
        )],
        dir.path(),
        &shard_hints,
        || {},
    )
    .unwrap();

    let (to_process, skipped) = filter_clean_indexed_candidates(
        dir.path(),
        vec![(path, payload.len() as u64)],
        1,
        &CancellationToken::new(),
    )
    .await
    .unwrap();

    assert!(to_process.is_empty());
    assert_eq!(skipped.files, 1);
    assert_eq!(skipped.bytes, payload.len() as u64);
}

#[tokio::test]
async fn clean_index_filter_defers_cache_setup_without_indexed_pointer() {
    let dir = tempfile::tempdir().unwrap();
    if !init_git_repo(dir.path()) {
        eprintln!("SKIP: git init failed");
        return;
    }

    let path = dir.path().join("new-model.bin");
    let payload = b"new model payload";
    std::fs::write(&path, payload).unwrap();
    let context = crate::git::worktree::WorktreeContext::resolve_from_path(dir.path()).unwrap();
    let cache_path = crate::cache::add_validation::cache_path_for_context(&context);
    assert!(!cache_path.exists());

    let (to_process, skipped) = filter_clean_indexed_candidates(
        dir.path(),
        vec![(path, payload.len() as u64)],
        1,
        &CancellationToken::new(),
    )
    .await
    .unwrap();

    assert_eq!(to_process.len(), 1);
    assert_eq!(skipped.files, 0);
    assert!(!cache_path.exists());
}

#[tokio::test]
#[cfg(unix)]
async fn clean_index_filter_reuses_verified_add_validation() {
    let dir = tempfile::tempdir().unwrap();
    if !init_git_repo(dir.path()) {
        eprintln!("SKIP: git init failed");
        return;
    }

    let path = dir.path().join("model.bin");
    let payload = b"model payload";
    std::fs::write(&path, payload).unwrap();
    make_file_mtime_old(&path);

    write_pointers_to_git_index(
        &[staged_entry(
            path.clone(),
            *blake3::hash(payload).as_bytes(),
            payload.len() as u64,
        )],
        dir.path(),
        &crate::cache::ShardHintCache::new(),
        || {},
    )
    .unwrap();
    crate::cache::add_validation::record_verified_paths(
        dir.path(),
        &[VerifiedPath {
            path: path.clone(),
            file_hash: *blake3::hash(payload).as_bytes(),
            size: payload.len() as u64,
            index_stat: crate::cmd::stream_stage::VerifiedIndexStat::from_path_no_follow(&path)
                .unwrap(),
        }],
    )
    .unwrap();

    let (to_process, skipped) = filter_clean_indexed_candidates(
        dir.path(),
        vec![(path, payload.len() as u64)],
        1,
        &CancellationToken::new(),
    )
    .await
    .unwrap();

    assert!(to_process.is_empty());
    assert_eq!(skipped.files, 1);
    assert_eq!(skipped.validation_cache_hits, 1);
    assert_eq!(skipped.validation_cache_hit_bytes, payload.len() as u64);
}

#[test]
#[cfg(unix)]
fn add_validation_rejects_file_changed_after_verified_read() {
    let dir = tempfile::tempdir().unwrap();
    if !init_git_repo(dir.path()) {
        eprintln!("SKIP: git init failed");
        return;
    }

    let path = dir.path().join("model.bin");
    let original = b"original payload";
    let replacement = b"replaced payload";
    assert_eq!(original.len(), replacement.len());
    std::fs::write(&path, original).unwrap();
    make_file_mtime_old(&path);
    let file_hash = *blake3::hash(original).as_bytes();
    let index_stat =
        crate::cmd::stream_stage::VerifiedIndexStat::from_path_no_follow(&path).unwrap();
    write_pointers_to_git_index(
        &[staged_entry(path.clone(), file_hash, original.len() as u64)],
        dir.path(),
        &crate::cache::ShardHintCache::new(),
        || {},
    )
    .unwrap();

    std::fs::write(&path, replacement).unwrap();
    crate::git::worktree::refresh_index_stats(dir.path(), std::slice::from_ref(&path)).unwrap();

    assert_eq!(
        crate::cache::add_validation::record_verified_paths(
            dir.path(),
            &[VerifiedPath {
                path,
                file_hash,
                size: original.len() as u64,
                index_stat,
            }],
        )
        .unwrap(),
        0
    );
}

#[test]
#[cfg(unix)]
fn add_validation_rejects_index_pointer_changed_after_verified_read() {
    let dir = tempfile::tempdir().unwrap();
    if !init_git_repo(dir.path()) {
        eprintln!("SKIP: git init failed");
        return;
    }

    let path = dir.path().join("model.bin");
    let payload = b"model payload";
    std::fs::write(&path, payload).unwrap();
    make_file_mtime_old(&path);
    let file_hash = *blake3::hash(payload).as_bytes();
    let index_stat =
        crate::cmd::stream_stage::VerifiedIndexStat::from_path_no_follow(&path).unwrap();
    write_pointers_to_git_index(
        &[staged_entry(path.clone(), file_hash, payload.len() as u64)],
        dir.path(),
        &crate::cache::ShardHintCache::new(),
        || {},
    )
    .unwrap();
    let mut other_hash = file_hash;
    other_hash[0] ^= 0xff;
    write_pointers_to_git_index(
        &[staged_entry(path.clone(), other_hash, payload.len() as u64)],
        dir.path(),
        &crate::cache::ShardHintCache::new(),
        || {},
    )
    .unwrap();

    assert_eq!(
        crate::cache::add_validation::record_verified_paths(
            dir.path(),
            &[VerifiedPath {
                path,
                file_hash,
                size: payload.len() as u64,
                index_stat,
            }],
        )
        .unwrap(),
        0
    );
}

#[tokio::test]
#[cfg(unix)]
async fn clean_index_filter_rehashes_same_size_same_mtime_replacement() {
    let dir = tempfile::tempdir().unwrap();
    if !init_git_repo(dir.path()) {
        eprintln!("SKIP: git init failed");
        return;
    }

    let path = dir.path().join("model.bin");
    let original = b"original payload";
    let replacement = b"replaced payload";
    assert_eq!(original.len(), replacement.len());
    std::fs::write(&path, original).unwrap();
    make_file_mtime_old(&path);
    write_pointers_to_git_index(
        &[staged_entry(
            path.clone(),
            *blake3::hash(original).as_bytes(),
            original.len() as u64,
        )],
        dir.path(),
        &crate::cache::ShardHintCache::new(),
        || {},
    )
    .unwrap();
    crate::cache::add_validation::record_verified_paths(
        dir.path(),
        &[VerifiedPath {
            path: path.clone(),
            file_hash: *blake3::hash(original).as_bytes(),
            size: original.len() as u64,
            index_stat: crate::cmd::stream_stage::VerifiedIndexStat::from_path_no_follow(&path)
                .unwrap(),
        }],
    )
    .unwrap();

    std::fs::write(&path, replacement).unwrap();
    make_file_mtime_old(&path);
    let (to_process, skipped) = filter_clean_indexed_candidates(
        dir.path(),
        vec![(path, replacement.len() as u64)],
        1,
        &CancellationToken::new(),
    )
    .await
    .unwrap();

    assert_eq!(to_process.len(), 1);
    assert_eq!(skipped.files, 0);
    assert_eq!(skipped.validation_cache_hits, 0);
}

#[tokio::test]
#[cfg(unix)]
async fn clean_index_filter_hashes_racy_pointer_once_then_uses_validation() {
    use bstr::ByteSlice;

    let dir = tempfile::tempdir().unwrap();
    if !init_git_repo(dir.path()) {
        eprintln!("SKIP: git init failed");
        return;
    }

    let path = dir.path().join("model.bin");
    let payload = b"model payload";
    std::fs::write(&path, payload).unwrap();
    make_file_mtime_old(&path);
    write_pointers_to_git_index(
        &[staged_entry(
            path.clone(),
            *blake3::hash(payload).as_bytes(),
            payload.len() as u64,
        )],
        dir.path(),
        &crate::cache::ShardHintCache::new(),
        || {},
    )
    .unwrap();

    let future = filetime::FileTime::from_system_time(
        std::time::SystemTime::now() + Duration::from_secs(60),
    );
    filetime::set_file_mtime(&path, future).unwrap();
    assert_eq!(
        crate::git::worktree::refresh_index_stats(dir.path(), std::slice::from_ref(&path)).unwrap(),
        1
    );
    let context = crate::git::worktree::WorktreeContext::resolve_from_path(dir.path()).unwrap();
    let index = gix_index::File::at(
        context.index_path(),
        gix_hash::Kind::Sha1,
        true,
        gix_index::decode::Options::default(),
    )
    .unwrap();
    let entry = index
        .entry_by_path_and_stage(
            git_index_path_bstring(Path::new("model.bin")).as_bstr(),
            gix_index::entry::Stage::Unconflicted,
        )
        .unwrap();
    assert!(
        entry.stat.is_racy(
            index.timestamp(),
            gix_index::entry::stat::Options::default()
        ),
        "fixture must exercise Git's racy-stat path"
    );

    let (_, first) = filter_clean_indexed_candidates(
        dir.path(),
        vec![(path.clone(), payload.len() as u64)],
        1,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    let (to_process, second) = filter_clean_indexed_candidates(
        dir.path(),
        vec![(path, payload.len() as u64)],
        1,
        &CancellationToken::new(),
    )
    .await
    .unwrap();

    assert_eq!(first.files, 1);
    assert_eq!(first.validation_cache_hits, 0);
    assert!(to_process.is_empty());
    assert_eq!(second.validation_cache_hits, 1);
}

#[tokio::test]
#[cfg(unix)]
async fn clean_index_filter_does_not_skip_mode_only_change() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    if !init_git_repo(dir.path()) {
        eprintln!("SKIP: git init failed");
        return;
    }
    let _ = std::process::Command::new("git")
        .args(["config", "core.filemode", "true"])
        .current_dir(dir.path())
        .status();

    let path = dir.path().join("model.bin");
    let payload = b"model payload";
    std::fs::write(&path, payload).unwrap();
    make_file_mtime_old(&path);

    let shard_hints = crate::cache::ShardHintCache::new();
    write_pointers_to_git_index(
        &[staged_entry(
            path.clone(),
            *blake3::hash(payload).as_bytes(),
            payload.len() as u64,
        )],
        dir.path(),
        &shard_hints,
        || {},
    )
    .unwrap();

    let mut perms = std::fs::metadata(&path).unwrap().permissions();
    perms.set_mode(perms.mode() | 0o111);
    std::fs::set_permissions(&path, perms).unwrap();
    make_file_mtime_old(&path);

    let (to_process, skipped) = filter_clean_indexed_candidates(
        dir.path(),
        vec![(path, payload.len() as u64)],
        1,
        &CancellationToken::new(),
    )
    .await
    .unwrap();

    assert_eq!(to_process.len(), 1);
    assert_eq!(skipped.files, 0);
    assert_eq!(skipped.bytes, 0);
}

#[tokio::test]
async fn clean_index_filter_does_not_trust_matching_stat_and_size() {
    let dir = tempfile::tempdir().unwrap();
    if !init_git_repo(dir.path()) {
        eprintln!("SKIP: git init failed");
        return;
    }

    let path = dir.path().join("model.bin");
    let original = b"original payload";
    let replacement = b"replaced payload";
    assert_eq!(original.len(), replacement.len());
    std::fs::write(&path, replacement).unwrap();
    make_file_mtime_old(&path);

    write_pointers_to_git_index(
        &[staged_entry(
            path.clone(),
            *blake3::hash(original).as_bytes(),
            original.len() as u64,
        )],
        dir.path(),
        &crate::cache::ShardHintCache::new(),
        || {},
    )
    .unwrap();

    let (to_process, skipped) = filter_clean_indexed_candidates(
        dir.path(),
        vec![(path, replacement.len() as u64)],
        1,
        &CancellationToken::new(),
    )
    .await
    .unwrap();

    assert_eq!(to_process.len(), 1);
    assert_eq!(skipped.files, 0);
    assert_eq!(skipped.bytes, 0);
}

#[test]
fn direct_index_writer_rejects_file_changed_after_staging() {
    let dir = tempfile::tempdir().unwrap();
    if !init_git_repo(dir.path()) {
        eprintln!("SKIP: git init failed");
        return;
    }

    let path = dir.path().join("model.bin");
    let original = b"original model payload";
    std::fs::write(&path, original).unwrap();
    let entry = staged_entry(
        path.clone(),
        *blake3::hash(original).as_bytes(),
        original.len() as u64,
    );
    std::fs::write(&path, b"changed model payload with a different size").unwrap();

    let shard_hints = crate::cache::ShardHintCache::new();
    let err = write_pointers_to_git_index(&[entry], dir.path(), &shard_hints, || {})
        .expect_err("changed file must fail before index publication");
    assert!(matches!(err, GitIndexWriteError::BeforeIndexMutation(_)));

    let status = std::process::Command::new("git")
        .args(["status", "--porcelain", "-z"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        status.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&status.stderr)
    );
    assert!(
        status.stdout.starts_with(b"?? "),
        "failed publication must leave the worktree file untracked"
    );
}

#[test]
fn direct_index_writer_does_not_publish_partial_batch_on_failure() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    let init = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&repo)
        .status()
        .unwrap();
    if !init.success() {
        eprintln!("SKIP: git init failed");
        return;
    }

    let good_path = repo.join("model.bin");
    let bad_path = repo.join("bad.bin");
    std::fs::write(&good_path, b"model payload").unwrap();
    std::fs::write(&bad_path, b"bad payload").unwrap();

    let sha = write_pointer_blob(&repo, b"pointer").unwrap();
    let good_stat =
        crate::cmd::stream_stage::VerifiedIndexStat::from_path_no_follow(&good_path).unwrap();
    let bad_stat =
        crate::cmd::stream_stage::VerifiedIndexStat::from_path_no_follow(&bad_path).unwrap();
    let err = publish_git_index_entries(
        &[
            GitIndexEntry {
                abs_path: good_path,
                mode: gix_index::entry::Mode::FILE,
                sha: sha.clone(),
                index_stat: good_stat,
            },
            GitIndexEntry {
                abs_path: bad_path,
                mode: gix_index::entry::Mode::FILE,
                sha: "not-a-git-object".to_owned(),
                index_stat: bad_stat,
            },
        ],
        &repo,
    )
    .expect_err("invalid object id must reject the batch");
    assert!(matches!(err, GitIndexWriteError::BeforeIndexMutation(_)));

    let ls_files = std::process::Command::new("git")
        .args(["ls-files", "-z"])
        .current_dir(&repo)
        .output()
        .unwrap();
    assert!(
        ls_files.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&ls_files.stderr)
    );
    assert!(
        ls_files.stdout.is_empty(),
        "batch failure must not leave sibling index entries"
    );
}

#[test]
fn direct_index_writer_reports_lock_contention_before_mutation() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    let init = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&repo)
        .status()
        .unwrap();
    if !init.success() {
        eprintln!("SKIP: git init failed");
        return;
    }

    let path = repo.join("model.bin");
    std::fs::write(&path, b"model payload").unwrap();
    std::fs::write(repo.join(".git/index.lock"), b"stale lock").unwrap();

    let shard_hints = crate::cache::ShardHintCache::new();
    let err = write_pointers_to_git_index(
        &[staged_entry(path, [10_u8; 32], 13)],
        &repo,
        &shard_hints,
        || {},
    )
    .expect_err("locked Git index must fail during publication");

    match err {
        GitIndexWriteError::BeforeIndexMutation(error) => {
            assert!(
                error.to_string().contains("failed to lock Git index"),
                "unexpected error: {error}"
            );
        }
        GitIndexWriteError::IndexMutationUncertain(error) => {
            panic!("lock contention must be certain before replacement, got {error}");
        }
    }
}

#[tokio::test]
async fn close_staging_before_indexing_flushes_then_refuses_live_refs() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join(".crab/staging");
    let staging = Arc::new(StagingArea::open(root.clone()).await.unwrap());
    let leaked_ref = Arc::clone(&staging);

    let data = b"durable before pointer write".to_vec();
    let file_hash = MerkleHash::from(*blake3::hash(&data).as_bytes());
    let chunk_hash = compute_data_hash(&data);
    staging
        .pre_register_file(&file_hash, data.len() as u64)
        .unwrap();
    let refs = vec![(&chunk_hash, data.as_slice())];
    staging
        .stage_chunks_batch(&refs, &file_hash, 0)
        .await
        .unwrap();

    let err = close_staging_before_indexing(staging)
        .await
        .expect_err("live staging refs must block Git pointer indexing");
    assert!(
        err.to_string().contains("refusing to write Git pointers"),
        "unexpected error: {err}"
    );

    drop(leaked_ref);
    let reopened = StagingArea::open(root).await.unwrap();
    assert_eq!(
        reopened.chunks_for_file(&file_hash).unwrap(),
        vec![chunk_hash],
        "flush must commit the segment boundary before refusing indexing"
    );
    let staged = reopened
        .get_chunk(&chunk_hash)
        .await
        .unwrap()
        .expect("chunk must survive recovery");
    assert_eq!(staged.as_ref(), data.as_slice());
    reopened.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_add_waits_then_observes_the_preceding_index_publication() {
    let dir = tempfile::tempdir().unwrap();
    let repo_root = dir.path().join("repo");
    std::fs::create_dir(&repo_root).unwrap();
    if !init_git_repo(&repo_root) {
        eprintln!("SKIP: git init failed");
        return;
    }
    let path = repo_root.join("model.bin");
    let data = b"concurrent add must observe the preceding pointer";
    std::fs::write(&path, data).unwrap();
    make_file_mtime_old(&path);
    let root = repo_root.join(".crab/staging");
    let holder = StagingArea::open(root.clone()).await.unwrap();
    let waiter = tokio::spawn({
        let root = root.clone();
        let repo_root = repo_root.clone();
        let path = path.clone();
        async move {
            let staging = open_add_staging(&root, &repo_root, &CancellationToken::new()).await?;
            let filtered = filter_clean_indexed_candidates(
                &repo_root,
                vec![(path, data.len() as u64)],
                1,
                &CancellationToken::new(),
            )
            .await;
            staging.close().await?;
            filtered
        }
    });

    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(
        !waiter.is_finished(),
        "a concurrent add must queue behind the active staging writer"
    );

    let pointer = Pointer {
        file_hash: *blake3::hash(data).as_bytes(),
        size: data.len() as u64,
        shard_hint: None,
    }
    .serialize();
    publish_git_index_entries(
        &[GitIndexEntry {
            abs_path: path,
            mode: gix_index::entry::Mode::FILE,
            sha: write_pointer_blob(&repo_root, &pointer).unwrap(),
            index_stat: crate::cmd::stream_stage::VerifiedIndexStat::from_path_no_follow(
                &repo_root.join("model.bin"),
            )
            .unwrap(),
        }],
        &repo_root,
    )
    .unwrap();
    drop(holder);

    let (candidates, skipped) = tokio::time::timeout(Duration::from_secs(5), waiter)
        .await
        .expect("queued add should acquire after release")
        .expect("add-open task should not panic")
        .expect("queued add should re-evaluate the current index");
    assert!(candidates.is_empty());
    assert_eq!(skipped.files, 1);
    assert_eq!(skipped.bytes, data.len() as u64);
}

#[tokio::test]
async fn committed_recipe_survives_same_path_restage_until_push() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    if !init_git_repo(&repo) {
        eprintln!("SKIP: git init failed");
        return;
    }
    let staging = StagingArea::open(repo.join(".crab/staging")).await.unwrap();
    let relative_path = PathBuf::from("model.bin");
    let first_data = b"committed staged version";
    let (first_batch, first_hash) =
        stage_publication_recipe(&staging, &relative_path, first_data).await;
    staging.mark_batch_published(&first_batch).unwrap();

    let pointer = Pointer {
        file_hash: first_hash.into(),
        size: first_data.len() as u64,
        shard_hint: None,
    };
    std::fs::write(repo.join(&relative_path), pointer.serialize()).unwrap();
    let add = std::process::Command::new("git")
        .args(["add", "model.bin"])
        .current_dir(&repo)
        .status()
        .unwrap();
    assert!(add.success());
    let commit = std::process::Command::new("git")
        .args([
            "-c",
            "user.name=Crab Test",
            "-c",
            "user.email=crab@example.invalid",
            "commit",
            "-qm",
            "first pointer",
        ])
        .current_dir(&repo)
        .status()
        .unwrap();
    assert!(commit.success());

    let second_data = b"replacement staged version";
    let (second_batch, second_hash) =
        stage_publication_recipe(&staging, &relative_path, second_data).await;
    let mut second_entry = staged_entry(
        repo.join(&relative_path),
        second_hash.into(),
        second_data.len() as u64,
    );
    second_entry.batch_id = Some(second_batch.clone());

    pin_committed_recipes_before_path_replacement(
        &staging,
        &repo,
        std::slice::from_ref(&second_entry),
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    staging.mark_batch_published(&second_batch).unwrap();

    assert!(
        staging
            .published_recipe_for_file(&first_hash)
            .unwrap()
            .is_some(),
        "the committed first version must remain push-visible"
    );
    assert!(
        staging
            .published_recipe_for_file(&second_hash)
            .unwrap()
            .is_some(),
        "the replacement must become the current path head"
    );
    staging.close().await.unwrap();
}

#[tokio::test]
async fn rollback_open_staging_entries_removes_unpublished_rows() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join(".crab/staging");
    let staging = StagingArea::open(root).await.unwrap();

    let data = b"unpublished successful sibling".to_vec();
    let file_hash_raw = *blake3::hash(&data).as_bytes();
    let file_hash = MerkleHash::from(file_hash_raw);
    let chunk_hash = compute_data_hash(&data);
    staging
        .pre_register_file(&file_hash, data.len() as u64)
        .unwrap();
    staging
        .stage_chunks_batch(&[(&chunk_hash, data.as_slice())], &file_hash, 0)
        .await
        .unwrap();

    let rows = rollback_open_staging_entries(
        &staging,
        &[staged_entry(
            dir.path().join("model.bin"),
            file_hash_raw,
            data.len() as u64,
        )],
        "test rollback",
    )
    .unwrap();

    assert_eq!(rows, 1);
    assert!(staging.chunks_for_file(&file_hash).unwrap().is_empty());
    staging.close().await.unwrap();
}

#[tokio::test]
async fn cancel_before_indexing_rolls_back_unpublished_rows() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join(".crab/staging");
    let staging = StagingArea::open(root).await.unwrap();

    let data = b"cancelled before git index publication".to_vec();
    let file_path = dir.path().join("model.bin");
    std::fs::write(&file_path, &data).unwrap();
    let file_hash_raw = *blake3::hash(&data).as_bytes();
    let file_hash = MerkleHash::from(file_hash_raw);
    let chunk_hash = compute_data_hash(&data);
    staging
        .pre_register_file(&file_hash, data.len() as u64)
        .unwrap();
    staging
        .stage_chunks_batch(&[(&chunk_hash, data.as_slice())], &file_hash, 0)
        .await
        .unwrap();

    let mut summary = AddSummary {
        files_staged: 1,
        files_skipped: 0,
        files_failed: 0,
        chunks_staged: 1,
        bytes_processed: data.len() as u64,
        staging_duration_ms: 0,
        planning_duration_ms: 0,
        flushing_duration_ms: 0,
        indexing_duration_ms: 0,
        duration_ms: 0,
        ..AddSummary::default()
    };
    let mut staged_entries = vec![staged_entry(file_path, file_hash_raw, data.len() as u64)];
    let cancel = CancellationToken::new();
    cancel.cancel();

    let err =
        abort_if_cancelled_before_indexing(&cancel, &staging, &mut summary, &mut staged_entries)
            .expect_err("cancelled add must stop before indexing");

    assert!(matches!(err, CrabError::Cancelled));
    assert!(staged_entries.is_empty());
    assert_eq!(summary.files_staged, 0);
    assert_eq!(summary.chunks_staged, 0);
    assert_eq!(summary.bytes_processed, 0);
    assert!(staging.chunks_for_file(&file_hash).unwrap().is_empty());
    staging.close().await.unwrap();
}

#[tokio::test]
async fn rollback_closed_staging_entries_removes_unpublished_rows() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join(".crab/staging");
    let staging = Arc::new(StagingArea::open(root.clone()).await.unwrap());

    let data = b"unpublished after index failure".to_vec();
    let file_hash_raw = *blake3::hash(&data).as_bytes();
    let file_hash = MerkleHash::from(file_hash_raw);
    let chunk_hash = compute_data_hash(&data);
    staging
        .pre_register_file(&file_hash, data.len() as u64)
        .unwrap();
    staging
        .stage_chunks_batch(&[(&chunk_hash, data.as_slice())], &file_hash, 0)
        .await
        .unwrap();
    close_staging_before_indexing(staging).await.unwrap();

    let rows = rollback_closed_staging_entries(
        &root,
        &[staged_entry(
            dir.path().join("model.bin"),
            file_hash_raw,
            data.len() as u64,
        )],
        "test rollback",
    )
    .await
    .unwrap();

    assert_eq!(rows, 1);
    let reopened = StagingAreaReadOnly::open(root).await.unwrap();
    assert!(reopened.chunks_for_file(&file_hash).unwrap().is_empty());
}

#[tokio::test]
async fn index_publication_failure_preserves_closed_staging_rows() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join(".crab/staging");
    let staging = Arc::new(StagingArea::open(root.clone()).await.unwrap());

    let data = b"preserve after git index uncertainty".to_vec();
    let file_hash_raw = *blake3::hash(&data).as_bytes();
    let file_hash = MerkleHash::from(file_hash_raw);
    let chunk_hash = compute_data_hash(&data);
    staging
        .pre_register_file(&file_hash, data.len() as u64)
        .unwrap();
    staging
        .stage_chunks_batch(&[(&chunk_hash, data.as_slice())], &file_hash, 0)
        .await
        .unwrap();
    close_staging_before_indexing(staging).await.unwrap();

    let error = handle_git_index_write_error(
        &root,
        &[staged_entry(
            dir.path().join("model.bin"),
            file_hash_raw,
            data.len() as u64,
        )],
        None,
        GitIndexWriteError::IndexMutationUncertain(CrabError::Internal(
            "git update-index failed".to_owned(),
        )),
    )
    .await;

    assert!(
        error.to_string().contains("git update-index failed"),
        "unexpected error: {error}"
    );
    let reopened = StagingAreaReadOnly::open(root).await.unwrap();
    assert_eq!(
        reopened.chunks_for_file(&file_hash).unwrap(),
        vec![chunk_hash]
    );
}

#[tokio::test]
async fn exclusive_add_open_recovers_publication_when_every_pointer_is_in_index() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    if !init_git_repo(&repo) {
        eprintln!("SKIP: git init failed");
        return;
    }
    let staging_root = repo.join(".crab/staging");
    let staging = StagingArea::open(staging_root.clone()).await.unwrap();
    let rel_path = PathBuf::from("model.bin");
    let data = b"publication recovery new index state";
    let (batch_id, file_hash) = stage_publication_recipe(&staging, &rel_path, data).await;
    let entry = publication_index_entry(&repo, &rel_path, b"crab pointer v1\n");
    let mut intent = None;

    publish_git_index_entries_with_tracking(
        std::slice::from_ref(&entry),
        &repo,
        &[],
        |entries, index| {
            intent = Some(staging.create_publication_intent(&[PublicationIntentEntry {
                batch_id,
                path: rel_path.clone(),
                expected_pointer_oid: entries[0].sha.clone(),
                previous_index_state: git_index_path_state(
                    index,
                    git_index_path_bstring(&rel_path).as_bstr(),
                ),
            }])?);
            Ok(())
        },
    )
    .unwrap();
    assert!(intent.is_some());
    staging.close().await.unwrap();

    let recovered = open_add_staging(&staging_root, &repo, &CancellationToken::new())
        .await
        .unwrap();

    assert!(
        recovered
            .unresolved_publication_intents()
            .unwrap()
            .is_empty()
    );
    assert!(
        recovered
            .published_recipe_for_file(&file_hash)
            .unwrap()
            .is_some(),
        "exact new index state must publish the staged recipe"
    );
}

#[tokio::test]
async fn publication_recovery_rolls_back_when_every_path_has_prior_state() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    if !init_git_repo(&repo) {
        eprintln!("SKIP: git init failed");
        return;
    }
    let staging_root = repo.join(".crab/staging");
    let staging = StagingArea::open(staging_root.clone()).await.unwrap();
    let rel_path = PathBuf::from("model.bin");
    let data = b"publication recovery prior index state";
    let (batch_id, file_hash) = stage_publication_recipe(&staging, &rel_path, data).await;
    let index = read_test_index(&repo);
    staging
        .create_publication_intent(&[PublicationIntentEntry {
            batch_id,
            path: rel_path.clone(),
            expected_pointer_oid: "1111111111111111111111111111111111111111".to_owned(),
            previous_index_state: git_index_path_state(
                &index,
                git_index_path_bstring(&rel_path).as_bstr(),
            ),
        }])
        .unwrap();
    staging.close().await.unwrap();

    let recovered = StagingAreaReadOnly::open(staging_root).await.unwrap();
    reconcile_publication_intents(&recovered, &repo, &CancellationToken::new())
        .await
        .unwrap();

    assert!(
        recovered
            .unresolved_publication_intents()
            .unwrap()
            .is_empty()
    );
    assert!(
        recovered
            .published_recipe_for_file(&file_hash)
            .unwrap()
            .is_none(),
        "exact prior index state must roll back the unpublished recipe"
    );
}

#[tokio::test]
async fn publication_recovery_preserves_attempt_while_git_index_is_locked() {
    for read_only in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        assert!(init_git_repo(&repo));
        let root = repo.join(".crab/staging");
        let staging = StagingArea::open(root.clone()).await.unwrap();
        let path = PathBuf::from("model.bin");
        let data = b"Git has not installed its pointer yet";
        let (batch_id, file_hash) = stage_publication_recipe(&staging, &path, data).await;
        let index = read_test_index(&repo);
        staging
            .create_publication_intent(&[PublicationIntentEntry {
                batch_id,
                path: path.clone(),
                expected_pointer_oid: "1111111111111111111111111111111111111111".to_owned(),
                previous_index_state: git_index_path_state(
                    &index,
                    git_index_path_bstring(&path).as_bstr(),
                ),
            }])
            .unwrap();
        let lock = gix_lock::Marker::acquire_to_hold_resource(
            repo.join(".git/index"),
            gix_lock::acquire::Fail::Immediately,
            None,
        )
        .unwrap();
        let (error, intents, bytes) = if read_only {
            staging.close().await.unwrap();
            let staging = StagingAreaReadOnly::open(root).await.unwrap();
            let result =
                reconcile_publication_intents(&staging, &repo, &CancellationToken::new()).await;
            (
                result.unwrap_err(),
                staging.unresolved_publication_intents().unwrap().len(),
                staging.get_chunk(&compute_data_hash(data)).await.unwrap(),
            )
        } else {
            let result =
                reconcile_publication_intents_writer(&staging, &repo, &CancellationToken::new());
            let state = (
                result.unwrap_err(),
                staging.unresolved_publication_intents().unwrap().len(),
                staging.get_chunk(&compute_data_hash(data)).await.unwrap(),
            );
            staging.close().await.unwrap();
            state
        };
        let owns_lock = repo.join(".git/index.lock").exists();
        drop(lock);
        assert!(
            matches!(error, CrabError::Io(_))
                && intents == 1
                && bytes.as_deref() == Some(data.as_slice())
                && owns_lock,
            "{file_hash}: recovery must preserve the attempt and other owner's lock"
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn publication_recovery_waits_for_real_git_clean_index_installation() {
    struct GitWriter(std::process::Child, PathBuf);
    impl Drop for GitWriter {
        fn drop(&mut self) {
            // Release the child filter as well as the Git parent on panic.
            let _ = std::fs::write(&self.1, b"");
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    assert!(init_git_repo(repo));
    let root = repo.join(".crab/staging");
    let staging = StagingArea::open(root.clone()).await.unwrap();
    let path = PathBuf::from("model.bin");
    let data = b"real Git clean has not returned its pointer";
    let (batch_id, file_hash) = stage_publication_recipe(&staging, &path, data).await;
    let pointer = Pointer {
        file_hash: file_hash.into(),
        size: data.len() as u64,
        shard_hint: None,
    }
    .serialize();
    let expected_pointer_oid = write_pointer_blob(repo, &pointer).unwrap();
    staging
        .create_publication_intent(&[PublicationIntentEntry {
            batch_id,
            path: path.clone(),
            expected_pointer_oid,
            previous_index_state: git_index_path_state(
                &read_test_index(repo),
                git_index_path_bstring(&path).as_bstr(),
            ),
        }])
        .unwrap();
    staging.close().await.unwrap();
    let staging = StagingAreaReadOnly::open(root).await.unwrap();
    std::fs::write(repo.join(&path), data).unwrap();
    std::fs::write(
        repo.join(".gitattributes"),
        b"model.bin filter=paused -text\n",
    )
    .unwrap();
    std::fs::write(repo.join("filter.pointer"), pointer).unwrap();
    std::fs::write(repo.join("filter.sh"),
        b"cat > /dev/null\n: > filter.ready\nwhile test ! -e filter.release; do sleep 0.01; done\ncat filter.pointer\n"
    ).unwrap();
    let mut git = GitWriter(
        std::process::Command::new("git")
            .args([
                "-c",
                "filter.paused.clean=sh filter.sh",
                "-c",
                "filter.paused.required=true",
                "add",
                "--",
                "model.bin",
            ])
            .current_dir(repo)
            .spawn()
            .unwrap(),
        repo.join("filter.release"),
    );
    tokio::time::timeout(Duration::from_secs(10), async {
        while !repo.join("filter.ready").exists() {
            assert!(
                git.0.try_wait().unwrap().is_none(),
                "Git exited before cleaning"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let blocked = reconcile_publication_intents(&staging, repo, &CancellationToken::new())
        .await
        .unwrap_err();
    let retained = staging.unresolved_publication_intents().unwrap().len() == 1
        && staging
            .get_chunk(&compute_data_hash(data))
            .await
            .unwrap()
            .as_deref()
            == Some(data.as_slice());
    std::fs::write(repo.join("filter.release"), b"").unwrap();
    let status = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Some(status) = git.0.try_wait().unwrap() {
                break status;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(status.success(), "Git index installation failed");
    reconcile_publication_intents(&staging, repo, &CancellationToken::new())
        .await
        .unwrap();
    assert!(
        matches!(blocked, CrabError::Io(_))
            && retained
            && staging.unresolved_publication_intents().unwrap().is_empty()
            && staging
                .published_recipe_for_file(&file_hash)
                .unwrap()
                .is_some()
            && !repo.join(".git/index.lock").exists(),
        "recovery must retain bytes during clean and publish after Git installs the pointer"
    );
}

#[tokio::test]
async fn publication_recovery_rejects_mixed_index_state() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    if !init_git_repo(&repo) {
        eprintln!("SKIP: git init failed");
        return;
    }
    let staging_root = repo.join(".crab/staging");
    let staging = StagingArea::open(staging_root.clone()).await.unwrap();
    let first_path = PathBuf::from("first.bin");
    let second_path = PathBuf::from("second.bin");
    let (first_batch, _) =
        stage_publication_recipe(&staging, &first_path, b"first staged file").await;
    let (second_batch, _) =
        stage_publication_recipe(&staging, &second_path, b"second staged file").await;
    let first_entry = publication_index_entry(&repo, &first_path, b"first pointer\n");
    let second_entry = publication_index_entry(&repo, &second_path, b"second pointer\n");
    let index = read_test_index(&repo);
    staging
        .create_publication_intent(&[
            PublicationIntentEntry {
                batch_id: first_batch,
                path: first_path.clone(),
                expected_pointer_oid: first_entry.sha.clone(),
                previous_index_state: git_index_path_state(
                    &index,
                    git_index_path_bstring(&first_path).as_bstr(),
                ),
            },
            PublicationIntentEntry {
                batch_id: second_batch,
                path: second_path.clone(),
                expected_pointer_oid: second_entry.sha.clone(),
                previous_index_state: git_index_path_state(
                    &index,
                    git_index_path_bstring(&second_path).as_bstr(),
                ),
            },
        ])
        .unwrap();
    publish_git_index_entries(std::slice::from_ref(&first_entry), &repo).unwrap();
    staging.close().await.unwrap();

    let recovered = StagingAreaReadOnly::open(staging_root).await.unwrap();
    let error = reconcile_publication_intents(&recovered, &repo, &CancellationToken::new())
        .await
        .expect_err("mixed publication state must fail closed");

    assert!(error.to_string().contains("ambiguous Git index state"));
    assert_eq!(recovered.unresolved_publication_intents().unwrap().len(), 1);
}

#[tokio::test]
async fn cancel_after_staging_close_rolls_back_unpublished_rows() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join(".crab/staging");
    let staging = Arc::new(StagingArea::open(root.clone()).await.unwrap());

    let data = b"cancelled after staging close".to_vec();
    let file_path = dir.path().join("model.bin");
    std::fs::write(&file_path, &data).unwrap();
    let file_hash_raw = *blake3::hash(&data).as_bytes();
    let file_hash = MerkleHash::from(file_hash_raw);
    let chunk_hash = compute_data_hash(&data);
    staging
        .pre_register_file(&file_hash, data.len() as u64)
        .unwrap();
    staging
        .stage_chunks_batch(&[(&chunk_hash, data.as_slice())], &file_hash, 0)
        .await
        .unwrap();
    close_staging_before_indexing(staging).await.unwrap();

    let mut summary = AddSummary {
        files_staged: 1,
        files_skipped: 0,
        files_failed: 0,
        chunks_staged: 1,
        bytes_processed: data.len() as u64,
        staging_duration_ms: 0,
        planning_duration_ms: 0,
        flushing_duration_ms: 0,
        indexing_duration_ms: 0,
        duration_ms: 0,
        ..AddSummary::default()
    };
    let mut staged_entries = vec![staged_entry(file_path, file_hash_raw, data.len() as u64)];
    let cancel = CancellationToken::new();
    cancel.cancel();

    let err =
        abort_if_cancelled_after_staging_close(&cancel, &root, &mut summary, &mut staged_entries)
            .await
            .expect_err("cancelled add must stop before indexing");

    assert!(matches!(err, CrabError::Cancelled));
    assert!(staged_entries.is_empty());
    assert_eq!(summary.files_staged, 0);
    assert_eq!(summary.chunks_staged, 0);
    assert_eq!(summary.bytes_processed, 0);
    let reopened = StagingAreaReadOnly::open(root).await.unwrap();
    assert!(reopened.chunks_for_file(&file_hash).unwrap().is_empty());
}

#[tokio::test]
async fn process_file_streams_and_stages_chunks() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("model.bin");
    let data: Vec<u8> = (0..(2 * 1024 * 1024) as u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 11) as u8)
        .collect();
    std::fs::write(&path, &data).unwrap();
    let staging = StagingArea::open(dir.path().join(".crab/staging"))
        .await
        .unwrap();
    let progress = Arc::new(AddProgress::new(vec![AddFileProgressSpec {
        name: "model.bin".to_owned(),
        total_bytes: data.len() as u64,
    }]));
    let file_progress = progress.file_progress(0).unwrap();

    let result = process_file(
        &path,
        dir.path(),
        &staging,
        &progress,
        &file_progress,
        None,
        None,
        &CancellationToken::new(),
    )
    .await
    .unwrap();

    assert_eq!(result.size, data.len() as u64);
    assert_eq!(result.file_hash, *blake3::hash(&data).as_bytes());
    assert_eq!(file_progress.bytes_done.load(Relaxed), data.len() as u64);
    assert_eq!(
        file_progress.chunk_bytes_done.load(Relaxed),
        data.len() as u64
    );
    assert_eq!(file_progress.state(), AddFileState::Done);
    assert_eq!(progress.files_done.load(Relaxed), 1);

    let staged = staging
        .chunks_for_file(&MerkleHash::from(result.file_hash))
        .unwrap();
    assert_eq!(staged.len(), result.chunks);
    assert_eq!(result.recipe.chunk_count(), result.chunks as u64);
    assert_eq!(
        result.recipe.file_hash(),
        MerkleHash::from(result.file_hash)
    );
    assert!(!staged.is_empty());
}

#[tokio::test]
async fn duplicate_candidate_reuses_representative_without_segment_append() {
    let dir = tempfile::tempdir().unwrap();
    let representative_path = dir.path().join("representative.bin");
    let duplicate_path = dir.path().join("duplicate.bin");
    let data: Vec<u8> = (0..(2 * 1024 * 1024) as u32)
        .map(|i| (i.wrapping_mul(1_103_515_245).wrapping_add(12_345) >> 9) as u8)
        .collect();
    std::fs::write(&representative_path, &data).unwrap();
    std::fs::write(&duplicate_path, &data).unwrap();

    let staging_root = dir.path().join(".crab/staging");
    let staging = StagingArea::open(staging_root.clone()).await.unwrap();
    let progress = Arc::new(AddProgress::new(vec![
        AddFileProgressSpec {
            name: "representative.bin".to_owned(),
            total_bytes: data.len() as u64,
        },
        AddFileProgressSpec {
            name: "duplicate.bin".to_owned(),
            total_bytes: data.len() as u64,
        },
    ]));
    let representative_progress = progress.file_progress(0).unwrap();
    let duplicate_progress = progress.file_progress(1).unwrap();

    let representative = process_file(
        &representative_path,
        dir.path(),
        &staging,
        &progress,
        &representative_progress,
        None,
        None,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    let segment_len_after_representative =
        std::fs::metadata(staging_root.join("segments/current.seg"))
            .unwrap()
            .len();
    let reusable = ReusableStagedFile {
        file_hash: representative.file_hash,
        size: representative.size,
        recipe: representative.recipe.clone(),
    };

    let duplicate = process_duplicate_candidate(
        &duplicate_path,
        dir.path(),
        &staging,
        &progress,
        &duplicate_progress,
        Some(reusable),
        None,
        None,
        &CancellationToken::new(),
    )
    .await
    .unwrap();

    let segment_len_after_duplicate = std::fs::metadata(staging_root.join("segments/current.seg"))
        .unwrap()
        .len();
    assert_eq!(duplicate.file_hash, representative.file_hash);
    assert_eq!(duplicate.recipe, representative.recipe);
    assert_eq!(
        segment_len_after_duplicate, segment_len_after_representative,
        "verified duplicate reuse must not append another staged copy"
    );
    assert_eq!(
        duplicate_progress.bytes_done.load(Relaxed),
        data.len() as u64
    );
    assert_eq!(
        duplicate_progress.chunk_bytes_done.load(Relaxed),
        data.len() as u64
    );
    assert_eq!(
        duplicate_progress.chunks_done.load(Relaxed),
        representative.chunks as u64
    );
    assert_eq!(progress.files_done.load(Relaxed), 2);

    assert!(
        staging
            .has_verified_local_recipe(&representative.recipe)
            .unwrap()
    );
    assert!(
        staging
            .published_recipe_for_file(&MerkleHash::from(representative.file_hash))
            .unwrap()
            .is_none(),
        "duplicate staging must remain push-invisible until Git index publication"
    );
}

#[tokio::test]
async fn duplicate_candidate_false_positive_falls_back_to_full_staging() {
    let dir = tempfile::tempdir().unwrap();
    let representative_path = dir.path().join("representative.bin");
    let candidate_path = dir.path().join("candidate.bin");
    let representative_data: Vec<u8> = (0..(2 * 1024 * 1024) as u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
        .collect();
    let candidate_data: Vec<u8> = (0..(2 * 1024 * 1024) as u32)
        .map(|i| (i.wrapping_mul(747_796_405).wrapping_add(2_891_336_453) >> 11) as u8)
        .collect();
    std::fs::write(&representative_path, &representative_data).unwrap();
    std::fs::write(&candidate_path, &candidate_data).unwrap();

    let staging_root = dir.path().join(".crab/staging");
    let staging = StagingArea::open(staging_root.clone()).await.unwrap();
    let progress = Arc::new(AddProgress::new(vec![
        AddFileProgressSpec {
            name: "representative.bin".to_owned(),
            total_bytes: representative_data.len() as u64,
        },
        AddFileProgressSpec {
            name: "candidate.bin".to_owned(),
            total_bytes: candidate_data.len() as u64,
        },
    ]));
    let representative_progress = progress.file_progress(0).unwrap();
    let candidate_progress = progress.file_progress(1).unwrap();

    let representative = process_file(
        &representative_path,
        dir.path(),
        &staging,
        &progress,
        &representative_progress,
        None,
        None,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    let segment_len_after_representative =
        std::fs::metadata(staging_root.join("segments/current.seg"))
            .unwrap()
            .len();
    let reusable = ReusableStagedFile {
        file_hash: representative.file_hash,
        size: representative.size,
        recipe: representative.recipe.clone(),
    };

    let candidate = process_duplicate_candidate(
        &candidate_path,
        dir.path(),
        &staging,
        &progress,
        &candidate_progress,
        Some(reusable),
        None,
        None,
        &CancellationToken::new(),
    )
    .await
    .unwrap();

    let segment_len_after_candidate = std::fs::metadata(staging_root.join("segments/current.seg"))
        .unwrap()
        .len();
    assert_ne!(candidate.file_hash, representative.file_hash);
    assert_eq!(
        candidate.file_hash,
        *blake3::hash(&candidate_data).as_bytes()
    );
    assert!(
        segment_len_after_candidate > segment_len_after_representative,
        "false-positive duplicate candidates must stage their own chunks"
    );
    assert_eq!(
        candidate_progress.bytes_done.load(Relaxed),
        candidate_data.len() as u64
    );
    assert_eq!(
        candidate_progress.chunk_bytes_done.load(Relaxed),
        candidate_data.len() as u64
    );
    assert_eq!(progress.files_done.load(Relaxed), 2);

    let representative_staged = staging
        .chunks_for_file(&MerkleHash::from(representative.file_hash))
        .unwrap();
    let candidate_staged = staging
        .chunks_for_file(&MerkleHash::from(candidate.file_hash))
        .unwrap();
    assert_eq!(representative_staged.len(), representative.chunks);
    assert_eq!(candidate_staged.len(), candidate.chunks);
    assert!(!candidate_staged.is_empty());
}
