use super::*;
use crab_workflow::Defaults;
use std::fs;
use std::process::Command;
use std::sync::Mutex;
use tempfile::TempDir;

/// Serialize env-mutating tests across threads so `CRAB_WORKFLOW_ENABLED`
/// can't race. The config subsystem reads it as part of
/// `Config::resolve_local()`.
static ENV_GUARD: Mutex<()> = Mutex::new(());

struct EnabledGuard;

impl EnabledGuard {
    fn new() -> (std::sync::MutexGuard<'static, ()>, Self) {
        let lock = ENV_GUARD.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: serialized via ENV_GUARD.
        unsafe { std::env::set_var("CRAB_WORKFLOW_ENABLED", "1") };
        (lock, Self)
    }
}

impl Drop for EnabledGuard {
    fn drop(&mut self) {
        // SAFETY: serialized via ENV_GUARD.
        unsafe { std::env::remove_var("CRAB_WORKFLOW_ENABLED") };
    }
}

#[test]
fn run_resolver_accepts_pinned_url_digest() {
    let tmp = TempDir::new().unwrap();
    let stage = StageName::parse("fetch").unwrap();
    let deps = vec![Dep::Url {
        url: "https://example.com/data.bin".to_owned(),
        digest: Some(format!("b3:{}", "56".repeat(32))),
    }];

    let hashes = resolve_dep_hashes(&stage, &deps, tmp.path()).unwrap();
    assert_eq!(
        hashes.get("https://example.com/data.bin"),
        Some(&[0x56; 32])
    );
}

#[test]
fn ordinary_run_rejects_checkpoint_before_planning() {
    let mut stage = Stage::new(
        StageName::parse("train").unwrap(),
        Cmd::Argv(vec!["train".to_owned()]),
    );
    let mut output = Out::new(PathBuf::from("model.bin"), OutKind::File);
    output.checkpoint = true;
    stage.outs.push(output);

    let error = validate_checkpoint_execution(&stage, false).unwrap_err();
    assert!(matches!(
        error,
        CrabError::Configuration { key, origin }
            if key == "workflow_checkpoint_requires_exp_run"
                && origin.contains("crab exp run")
    ));
    validate_checkpoint_execution(&stage, true).unwrap();
}

#[test]
fn run_resolver_accepts_unpinned_http_url_dep() {
    let tmp = TempDir::new().unwrap();
    let stage = StageName::parse("fetch").unwrap();
    let url = crate::workflow::stage::test_support::serve_http_body_n(b"run-url-body", 2);
    let deps = vec![Dep::Url {
        url: url.clone(),
        digest: None,
    }];

    let hashes = resolve_dep_hashes(&stage, &deps, tmp.path()).unwrap();
    assert_eq!(
        hashes.get(&url),
        Some(blake3::hash(b"run-url-body").as_bytes())
    );
}

#[test]
fn run_resolver_expands_remote_alias_url_dep() {
    let tmp = TempDir::new().unwrap();
    let stage = StageName::parse("fetch").unwrap();
    let base_url = crate::workflow::stage::test_support::serve_http_body_n(b"run-alias-body", 2);
    let base_url = base_url.trim_end_matches("data.bin").to_owned();
    let deps = vec![Dep::Url {
        url: "remote://datasets/raw.csv".to_owned(),
        digest: None,
    }];
    let aliases = BTreeMap::from([("datasets".to_owned(), base_url)]);

    let hashes = resolve_dep_hashes_with_aliases(&stage, &deps, tmp.path(), &aliases).unwrap();

    assert_eq!(
        hashes.get("remote://datasets/raw.csv"),
        Some(blake3::hash(b"run-alias-body").as_bytes())
    );
}

#[test]
fn run_resolver_rejects_unpinned_unsupported_url_dep() {
    let tmp = TempDir::new().unwrap();
    let stage = StageName::parse("fetch").unwrap();
    let deps = vec![Dep::Url {
        url: "ssh://example.com/data.bin".to_owned(),
        digest: None,
    }];

    let err = resolve_dep_hashes(&stage, &deps, tmp.path())
        .expect_err("unsupported URL deps need provider fetch support");
    assert!(matches!(err, CrabError::StageRemoteExecutionUnsupported));
}

/// Base args using repo-relative paths so `Out::validate` accepts
/// the out paths. `cp` is invoked with absolute paths via the tmp
/// dir so the child actually finds the dep.
fn base_args(tmp: &Path) -> RunArgs {
    RunArgs {
        name: Some("copy".into()),
        deps: vec![PathBuf::from("a.txt")],
        outs: vec![PathBuf::from("b.txt")],
        env: vec![],
        empty_env: false,
        timeout: None,
        hermetic: false,
        nondeterministic: false,
        force: false,
        dry_run: false,
        interactive: false,
        cache_only: false,
        no_run_cache: false,
        no_commit: false,
        no_overwrite: false,
        resume_trust_outputs: false,
        abandon: None,
        explain_miss: false,
        lock_timeout: None,
        no_wait: false,
        json: false,
        jsonl: false,
        recursive: false,
        single_item: false,
        downstream: false,
        force_downstream: false,
        pipeline: false,
        all_pipelines: false,
        keep_going: false,
        ignore_errors: false,
        parallelism: None,
        cache_push: false,
        allow_missing: false,
        pull: false,
        validate: false,
        #[cfg(feature = "watch")]
        watch: false,
        workflow: None,
        stages: None,
        glob: false,
        cmd: vec![
            "/bin/cp".into(),
            tmp.join("a.txt").to_string_lossy().into(),
            tmp.join("b.txt").to_string_lossy().into(),
        ],
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn contended_inline_run_preserves_holder_sidecars() {
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("a.txt"), b"input").unwrap();
    let workflow_root = tmp.path().join(".crab/workflow");
    let _holder = SchedulerLock::try_acquire(&workflow_root).unwrap().unwrap();
    let sidecar = tmp
        .path()
        .join(format!("b.txt.crab.tmp.{}", Uuid::now_v7()));
    fs::write(&sidecar, b"active output").unwrap();
    for cache_only in [false, true] {
        let mut args = base_args(tmp.path());
        args.no_wait = true;
        args.cache_only = cache_only;
        let result = run_inline_single_stage(
            &args,
            tmp.path(),
            OutputMode::Text,
            &Config::default(),
            RunInvocationOptions::default(),
        )
        .await;
        assert!(
            matches!(result, Err(CrabError::WorkflowLockTimeout { .. })),
            "{result:?}"
        );
        assert_eq!(fs::read(&sidecar).unwrap(), b"active output");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn invalid_stage_name_is_rejected() {
    let (_lock, _guard) = EnabledGuard::new();
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("a.txt"), b"hi").unwrap();

    let mut args = base_args(tmp.path());
    args.name = Some("has spaces".into());
    let err = run_in(&args, tmp.path(), OutputMode::Text)
        .await
        .expect_err("space in name must fail");
    assert!(
        matches!(err, CrabError::WorkflowStageNameInvalid { .. }),
        "wrong variant: {err}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn local_execution_does_not_resolve_the_repository_remote() {
    let (_lock, _guard) = EnabledGuard::new();
    for mode in ["inline", "single", "dag"] {
        let tmp = TempDir::new().unwrap();
        fs::create_dir(tmp.path().join(".crab")).unwrap();
        fs::write(
            tmp.path().join(".crab/local.toml"),
            "[remote]\nurl = \"invalid-remote\"\n",
        )
        .unwrap();
        fs::write(
            tmp.path().join("crab.yaml"),
            "stages:\n  report:\n    cmd: echo local>result.txt\n    outs: [result.txt]\n",
        )
        .unwrap();
        let mut args = yaml_base_args();
        match mode {
            "inline" => {
                args.name = Some("report".into());
                args.outs = vec!["result.txt".into()];
                args.cmd = if cfg!(windows) {
                    vec![
                        "cmd.exe".into(),
                        "/D".into(),
                        "/S".into(),
                        "/C".into(),
                        "echo local>result.txt".into(),
                    ]
                } else {
                    vec![
                        "/bin/sh".into(),
                        "-c".into(),
                        "echo local>result.txt".into(),
                    ]
                };
            }
            "single" => args.cmd = vec!["report".into()],
            _ => {}
        }
        run_in(&args, tmp.path(), OutputMode::Text)
            .await
            .unwrap_or_else(|error| panic!("{mode} local execution contacted its remote: {error}"));
        assert_eq!(
            fs::read_to_string(tmp.path().join("result.txt"))
                .unwrap()
                .trim(),
            "local",
            "{mode}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn cache_push_requires_a_configured_remote() {
    let (_lock, _guard) = EnabledGuard::new();
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("a.txt"), b"hi").unwrap();

    let mut args = base_args(tmp.path());
    args.cache_push = true;
    let error = run_in(&args, tmp.path(), OutputMode::Text)
        .await
        .expect_err("cache push must not silently fall back to local-only execution");
    assert!(
        matches!(
            &error,
            CrabError::Configuration { key, .. } if key == "workflow_remote_required"
        ),
        "wrong variant: {error:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn hermetic_flag_executes_or_reports_unsupported_backend() {
    let (_lock, _guard) = EnabledGuard::new();
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("a.txt"), b"hi").unwrap();

    let mut args = base_args(tmp.path());
    args.hermetic = true;
    let result = run_in_with_options(
        &args,
        tmp.path(),
        OutputMode::Text,
        RunInvocationOptions {
            child_output: OutputMirroring::None,
            ..RunInvocationOptions::default()
        },
    )
    .await;
    if cfg!(target_os = "macos") && Path::new("/usr/bin/sandbox-exec").is_file() {
        result.expect("--hermetic should execute through the sandbox");
        assert_eq!(fs::read(tmp.path().join("b.txt")).unwrap(), b"hi");
    } else {
        match result.expect_err("--hermetic should require a supported backend") {
            CrabError::Configuration { key, origin } => {
                assert!(key.contains("copy"));
                assert!(origin.contains("sandbox-exec"));
            }
            other => panic!("wrong variant: {other}"),
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn hermetic_flag_reports_undeclared_read_path() {
    let (_lock, _guard) = EnabledGuard::new();
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("a.txt"), b"hi").unwrap();
    fs::write(tmp.path().join("secret.txt"), b"nope").unwrap();

    let mut args = base_args(tmp.path());
    args.hermetic = true;
    args.cmd = vec![
        "/bin/sh".into(),
        "-c".into(),
        "cat secret.txt > b.txt".into(),
    ];
    let result = run_in_with_options(
        &args,
        tmp.path(),
        OutputMode::Text,
        RunInvocationOptions {
            child_output: OutputMirroring::None,
            ..RunInvocationOptions::default()
        },
    )
    .await;
    if cfg!(target_os = "macos") && Path::new("/usr/bin/sandbox-exec").is_file() {
        match result.expect_err("undeclared read must fail hermetic execution") {
            CrabError::WorkflowHermeticViolation { stage, path } => {
                assert_eq!(stage, "copy");
                assert_eq!(
                    path,
                    fs::canonicalize(tmp.path()).unwrap().join("secret.txt")
                );
            }
            other => panic!("wrong variant: {other}"),
        }
    } else {
        assert!(matches!(result, Err(CrabError::Configuration { .. })));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn hermetic_flag_reports_undeclared_write_path() {
    let (_lock, _guard) = EnabledGuard::new();
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("a.txt"), b"hi").unwrap();

    let mut args = base_args(tmp.path());
    args.hermetic = true;
    args.cmd = vec![
        "/bin/sh".into(),
        "-c".into(),
        "cat a.txt > secret-out.txt".into(),
    ];
    let result = run_in_with_options(
        &args,
        tmp.path(),
        OutputMode::Text,
        RunInvocationOptions {
            child_output: OutputMirroring::None,
            ..RunInvocationOptions::default()
        },
    )
    .await;
    if cfg!(target_os = "macos") && Path::new("/usr/bin/sandbox-exec").is_file() {
        match result.expect_err("undeclared write must fail hermetic execution") {
            CrabError::WorkflowHermeticViolation { stage, path } => {
                assert_eq!(stage, "copy");
                assert_eq!(
                    path,
                    fs::canonicalize(tmp.path()).unwrap().join("secret-out.txt")
                );
            }
            other => panic!("wrong variant: {other}"),
        }
    } else {
        assert!(matches!(result, Err(CrabError::Configuration { .. })));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn missing_dep_reports_dep_missing() {
    let (_lock, _guard) = EnabledGuard::new();
    let tmp = TempDir::new().unwrap();
    // Dep path deliberately missing.
    let args = base_args(tmp.path());
    let err = run_in(&args, tmp.path(), OutputMode::Text)
        .await
        .expect_err("missing dep must fail");
    assert!(
        matches!(err, CrabError::StageDepMissing { .. }),
        "wrong variant: {err}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn pull_hydrates_missing_tracked_dependency_atomically() {
    let tmp = TempDir::new().unwrap();
    let git = |args: &[&str]| {
        Command::new("git")
            .args(args)
            .current_dir(tmp.path())
            .status()
            .unwrap()
    };
    assert!(git(&["init", "-q"]).success());
    fs::write(tmp.path().join("dep.txt"), b"snapshot payload").unwrap();
    assert!(git(&["add", "dep.txt"]).success());
    assert!(
        git(&[
            "-c",
            "user.name=Crab Test",
            "-c",
            "user.email=crab-test@example.invalid",
            "commit",
            "-qm",
            "snapshot",
        ])
        .success()
    );
    fs::remove_file(tmp.path().join("dep.txt")).unwrap();

    let mut stage = Stage::new(
        StageName::parse("train").unwrap(),
        Cmd::Argv(vec!["true".to_owned()]),
    );
    stage.deps.push(Dep::Path(PathBuf::from("dep.txt")));
    let pulled = try_pull_missing_deps(
        stage.clone(),
        stage.name.as_str().to_owned(),
        tmp.path().to_path_buf(),
        Config::default(),
    )
    .await
    .unwrap();

    assert_eq!(pulled, vec![PathBuf::from("dep.txt")]);
    assert_eq!(
        fs::read(tmp.path().join("dep.txt")).unwrap(),
        b"snapshot payload"
    );
    assert!(
        fs::read_dir(tmp.path())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .all(|entry| !entry
                .file_name()
                .to_string_lossy()
                .starts_with(".crab-pull-"))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn workflow_disabled_returns_config_error() {
    let _lock = ENV_GUARD.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: serialized via ENV_GUARD.
    unsafe { std::env::set_var("CRAB_WORKFLOW_ENABLED", "false") };
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("a.txt"), b"hi").unwrap();
    let args = base_args(tmp.path());
    let result = run_in(&args, tmp.path(), OutputMode::Text).await;
    // SAFETY: serialized via ENV_GUARD.
    unsafe { std::env::remove_var("CRAB_WORKFLOW_ENABLED") };
    let err = result.expect_err("disabled workflow must fail");
    assert!(
        matches!(err, CrabError::WorkflowDisabled),
        "wrong variant: {err}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn happy_path_runs_and_second_invocation_hits_cache() {
    let (_lock, _guard) = EnabledGuard::new();
    let tmp = TempDir::new().unwrap();
    // cwd has to match repo_root so `cp` writes and the executor
    // verifies at the same relative path.
    let prev_cwd = std::env::current_dir().unwrap();
    std::env::set_current_dir(tmp.path()).unwrap();

    fs::write(tmp.path().join("a.txt"), b"payload").unwrap();
    let args = base_args(tmp.path());

    let result = run_in(&args, tmp.path(), OutputMode::Text).await;

    // Restore cwd before panicking — otherwise later tests race.
    std::env::set_current_dir(&prev_cwd).unwrap();
    result.expect("first run should succeed");

    assert_eq!(
        fs::read(tmp.path().join("b.txt")).unwrap(),
        b"payload".to_vec()
    );

    // Second run: deps unchanged → cache hit. Leave the out file in
    // place; the materialize path should detect the hash match and
    // no-op the write without touching disk.
    std::env::set_current_dir(tmp.path()).unwrap();
    let result = run_in(&args, tmp.path(), OutputMode::Text).await;
    std::env::set_current_dir(&prev_cwd).unwrap();
    result.expect("second run should hit cache");

    assert_eq!(
        fs::read(tmp.path().join("b.txt")).unwrap(),
        b"payload".to_vec()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn force_reexecutes_even_on_cache_hit() {
    let (_lock, _guard) = EnabledGuard::new();
    let tmp = TempDir::new().unwrap();
    let prev_cwd = std::env::current_dir().unwrap();
    std::env::set_current_dir(tmp.path()).unwrap();

    fs::write(tmp.path().join("a.txt"), b"x").unwrap();

    let args = base_args(tmp.path());
    let result = run_in(&args, tmp.path(), OutputMode::Text).await;
    std::env::set_current_dir(&prev_cwd).unwrap();
    result.expect("first run succeeds");

    // The cache entry exists. With --force the executor re-runs cp,
    // so the out file is recreated from the live dep. Replacing cp
    // with a guaranteed failure proves the executor ran.
    let mut force_args = base_args(tmp.path());
    force_args.force = true;
    force_args.cmd = vec!["/bin/sh".into(), "-c".into(), "exit 77".into()];

    std::env::set_current_dir(tmp.path()).unwrap();
    let err_result = run_in(&force_args, tmp.path(), OutputMode::Text).await;
    std::env::set_current_dir(&prev_cwd).unwrap();
    let err = err_result.expect_err("--force must re-execute");
    match err {
        CrabError::StageExecFailed { exit_code, .. } => assert_eq!(exit_code, 77),
        other => panic!("wrong variant: {other}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn no_run_cache_reexecutes_existing_cache_entry() {
    let (_lock, _guard) = EnabledGuard::new();
    let tmp = TempDir::new().unwrap();
    let prev_cwd = std::env::current_dir().unwrap();
    std::env::set_current_dir(tmp.path()).unwrap();

    let mut args = base_args(tmp.path());
    args.name = Some("count".into());
    args.deps = vec![];
    args.outs = vec![PathBuf::from("out.txt")];
    args.cmd = vec![
        "/bin/sh".into(),
        "-c".into(),
        "n=$(cat counter 2>/dev/null || echo 0); \
             n=$((n + 1)); \
             printf '%s\\n' \"$n\" > counter; \
             printf '%s\\n' \"$n\" > out.txt"
            .into(),
    ];

    let first = run_in(&args, tmp.path(), OutputMode::Text).await;
    if let Err(err) = first {
        std::env::set_current_dir(&prev_cwd).unwrap();
        panic!("first run succeeds: {err}");
    }
    std::fs::remove_file(tmp.path().join("out.txt")).unwrap();

    args.no_run_cache = true;
    let second = run_in(&args, tmp.path(), OutputMode::Text).await;
    std::env::set_current_dir(&prev_cwd).unwrap();

    second.expect("--no-run-cache re-executes cached stage");
    assert_eq!(
        fs::read_to_string(tmp.path().join("out.txt")).unwrap(),
        "2\n"
    );
    assert_eq!(
        fs::read_to_string(tmp.path().join("counter")).unwrap(),
        "2\n"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn no_commit_executes_without_writing_run_cache_entry() {
    let (_lock, _guard) = EnabledGuard::new();
    let tmp = TempDir::new().unwrap();
    let prev_cwd = std::env::current_dir().unwrap();
    std::env::set_current_dir(tmp.path()).unwrap();

    let mut args = base_args(tmp.path());
    args.name = Some("count".into());
    args.deps = vec![];
    args.outs = vec![PathBuf::from("out.txt")];
    args.no_commit = true;
    args.cmd = vec![
        "/bin/sh".into(),
        "-c".into(),
        "n=$(cat counter 2>/dev/null || echo 0); \
             n=$((n + 1)); \
             printf '%s\\n' \"$n\" > counter; \
             printf '%s\\n' \"$n\" > out.txt"
            .into(),
    ];

    let first = run_in(&args, tmp.path(), OutputMode::Text).await;
    if let Err(err) = first {
        std::env::set_current_dir(&prev_cwd).unwrap();
        panic!("first run succeeds: {err}");
    }
    assert!(
        tmp.path().join("crab.lock").exists(),
        "--no-commit still updates the lockfile"
    );
    std::fs::remove_file(tmp.path().join("out.txt")).unwrap();

    args.no_commit = false;
    let second = run_in(&args, tmp.path(), OutputMode::Text).await;
    std::env::set_current_dir(&prev_cwd).unwrap();

    second.expect("second run executes because no cache entry was written");
    assert_eq!(
        fs::read_to_string(tmp.path().join("out.txt")).unwrap(),
        "2\n"
    );
    assert_eq!(
        fs::read_to_string(tmp.path().join("counter")).unwrap(),
        "2\n"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn force_reexecutes_existing_cache_entry_with_same_hash() {
    let (_lock, _guard) = EnabledGuard::new();
    let tmp = TempDir::new().unwrap();
    let prev_cwd = std::env::current_dir().unwrap();
    std::env::set_current_dir(tmp.path()).unwrap();

    let mut args = base_args(tmp.path());
    args.name = Some("count".into());
    args.deps = vec![];
    args.outs = vec![PathBuf::from("out.txt")];
    args.cmd = vec![
        "/bin/sh".into(),
        "-c".into(),
        "n=$(cat counter 2>/dev/null || echo 0); \
             n=$((n + 1)); \
             printf '%s\\n' \"$n\" > counter; \
             printf '%s\\n' \"$n\" > out.txt"
            .into(),
    ];

    let first = run_in(&args, tmp.path(), OutputMode::Text).await;
    if let Err(err) = first {
        std::env::set_current_dir(&prev_cwd).unwrap();
        panic!("first run succeeds: {err}");
    }

    args.force = true;
    let second = run_in(&args, tmp.path(), OutputMode::Text).await;
    std::env::set_current_dir(&prev_cwd).unwrap();

    second.expect("--force re-executes cached stage");
    assert_eq!(
        fs::read_to_string(tmp.path().join("counter")).unwrap(),
        "2\n"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn dry_run_emits_stage_hash_without_executing() {
    let (_lock, _guard) = EnabledGuard::new();
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("a.txt"), b"x").unwrap();

    let mut args = base_args(tmp.path());
    args.dry_run = true;
    // cp would fail since b.txt is missing on disk and the dest dir
    // exists. We assert the command never ran by checking that the
    // out file is absent afterwards.
    run_in(&args, tmp.path(), OutputMode::Text)
        .await
        .expect("dry run is pure");
    assert!(
        !tmp.path().join("b.txt").exists(),
        "dry run must not execute the command"
    );
}

#[test]
fn abandon_marks_journal_aborted() {
    let tmp = TempDir::new().unwrap();
    let run_id = Uuid::now_v7();
    // Seed a journal with a run row we can abandon.
    let journal_path = tmp
        .path()
        .join(".crab")
        .join("workflow")
        .join("runs")
        .join(run_id.to_string())
        .join("journal.db");
    let journal = Journal::open(&journal_path).unwrap();
    journal
        .insert_run_start(run_id, env!("CARGO_PKG_VERSION"), "test")
        .unwrap();
    drop(journal);

    abandon_in(tmp.path(), run_id, OutputMode::Text).unwrap();

    let reopened = Journal::open(&journal_path).unwrap();
    assert_eq!(
        reopened.run_outcome(run_id).unwrap(),
        Some(RunOutcome::Aborted)
    );
}

#[test]
fn build_env_spec_branches() {
    let mut args = RunArgs {
        name: None,
        deps: vec![],
        outs: vec![],
        env: vec![],
        empty_env: false,
        timeout: None,
        hermetic: false,
        nondeterministic: false,
        force: false,
        dry_run: false,
        interactive: false,
        cache_only: false,
        no_run_cache: false,
        no_commit: false,
        no_overwrite: false,
        resume_trust_outputs: false,
        abandon: None,
        explain_miss: false,
        lock_timeout: None,
        no_wait: false,
        json: false,
        jsonl: false,
        recursive: false,
        single_item: false,
        downstream: false,
        force_downstream: false,
        pipeline: false,
        all_pipelines: false,
        keep_going: false,
        ignore_errors: false,
        parallelism: None,
        cache_push: false,
        allow_missing: false,
        pull: false,
        validate: false,
        #[cfg(feature = "watch")]
        watch: false,
        workflow: None,
        stages: None,
        glob: false,
        cmd: vec![],
    };
    assert!(matches!(build_env_spec(&args), EnvSpec::Inherit));
    args.empty_env = true;
    assert!(matches!(build_env_spec(&args), EnvSpec::Empty));
    args.empty_env = false;
    args.env = vec!["PATH".into()];
    match build_env_spec(&args) {
        EnvSpec::Allowlist(v) => assert_eq!(v, vec!["PATH".to_owned()]),
        other => panic!("wrong variant: {other:?}"),
    }
}

#[test]
fn cli_dep_parses_dvc_url_deps() {
    assert!(matches!(
        cli_dep(&PathBuf::from("s3://bucket/data.csv")),
        Dep::Url { ref url, digest: None } if url == "s3://bucket/data.csv"
    ));
    assert!(matches!(
        cli_dep(&PathBuf::from("data/input.csv")),
        Dep::Path(path) if path == PathBuf::from("data/input.csv")
    ));
}

#[test]
fn parse_timeout_covers_suffixes() {
    assert_eq!(parse_timeout(None).unwrap(), None);
    assert_eq!(
        parse_timeout(Some("30s")).unwrap(),
        Some(std::time::Duration::from_secs(30))
    );
    assert_eq!(
        parse_timeout(Some("5m")).unwrap(),
        Some(std::time::Duration::from_secs(300))
    );
    assert_eq!(
        parse_timeout(Some("1h")).unwrap(),
        Some(std::time::Duration::from_secs(3600))
    );
    assert_eq!(
        parse_timeout(Some("42")).unwrap(),
        Some(std::time::Duration::from_secs(42))
    );
    assert!(parse_timeout(Some("abc")).is_err());
}

// --- Yaml-backed run_in modes ---

/// RunArgs with no inline flags — used by the yaml dispatcher
/// tests. The caller adds the positional stage name (or leaves
/// `cmd` empty for DAG mode) before running.
fn yaml_base_args() -> RunArgs {
    RunArgs {
        name: None,
        deps: vec![],
        outs: vec![],
        env: vec![],
        empty_env: false,
        timeout: None,
        hermetic: false,
        nondeterministic: false,
        force: false,
        dry_run: false,
        interactive: false,
        cache_only: false,
        no_run_cache: false,
        no_commit: false,
        no_overwrite: false,
        resume_trust_outputs: false,
        abandon: None,
        explain_miss: false,
        lock_timeout: None,
        no_wait: false,
        json: false,
        jsonl: false,
        recursive: false,
        single_item: false,
        downstream: false,
        force_downstream: false,
        pipeline: false,
        all_pipelines: false,
        keep_going: false,
        ignore_errors: false,
        parallelism: None,
        cache_push: false,
        allow_missing: false,
        pull: false,
        validate: false,
        #[cfg(feature = "watch")]
        watch: false,
        workflow: None,
        stages: None,
        glob: false,
        cmd: vec![],
    }
}

fn selected_stage_names(args: &RunArgs, yaml_text: &str) -> BTreeSet<String> {
    let workflow = yaml::parse(yaml_text).expect("workflow parses");
    let graph = Graph::build(&workflow.stages).expect("graph builds");
    filter_stages(args, &workflow, &graph)
        .expect("filter resolves")
        .expect("filter active")
        .into_iter()
        .map(|name| name.as_str().to_owned())
        .collect()
}

fn selected_stage_names_from_workflow(args: &RunArgs, workflow: &Workflow) -> BTreeSet<String> {
    let graph = Graph::build(&workflow.stages).expect("graph builds");
    filter_stages(args, workflow, &graph)
        .expect("filter resolves")
        .expect("filter active")
        .into_iter()
        .map(|name| name.as_str().to_owned())
        .collect()
}

fn workflow_with_effective_stages(names: &[&str]) -> Workflow {
    let stages = names
        .iter()
        .map(|name| {
            let stage_name = StageName::parse_effective(name).expect("valid effective name");
            (
                stage_name.clone(),
                Stage::new(stage_name, Cmd::Shell("true".to_owned())),
            )
        })
        .collect();
    Workflow {
        params: Vec::new(),
        metrics: Vec::new(),
        plots: Vec::new(),
        plot_configs: Vec::new(),
        artifacts: crab_workflow::ArtifactMetadata::default(),
        defaults: Defaults::default(),
        stages,
        workflow_membership: BTreeMap::new(),
    }
}

fn target_selection_yaml() -> &'static str {
    r#"stages:
  prepare:
    cmd: "true"
    outs:
      - prepared.txt
  train_a:
    cmd: "true"
    deps:
      - prepared.txt
    outs:
      - train-a.txt
  train_b:
    cmd: "true"
    deps:
      - prepared.txt
    outs:
      - train-b.txt
  evaluate:
    cmd: "true"
    deps:
      - train-a.txt
    outs:
      - metrics.json
  archive:
    cmd: "true"
    deps:
      - metrics.json
    outs:
      - archive.txt
  standalone:
    cmd: "true"
    outs:
      - standalone.txt
"#
}

#[test]
fn run_args_accept_dvc_target_flags() {
    let args = RunArgs::try_parse_from(["run", "--single-item", "--glob", "train_*"])
        .expect("single item glob parses");
    assert!(args.single_item);
    assert!(args.glob);
    assert_eq!(args.cmd, vec!["train_*".to_owned()]);

    let args = RunArgs::try_parse_from(["run", "--single-item", "train", "--json"])
        .expect("output flags parse after targets");
    assert!(args.single_item);
    assert!(args.json);
    assert_eq!(args.cmd, vec!["train".to_owned()]);

    let args = RunArgs::try_parse_from([
        "run",
        "--name",
        "copy",
        "--deps",
        "a.txt",
        "--outs",
        "b.txt",
        "--",
        "/bin/sh",
        "-c",
        "cp a.txt b.txt",
    ])
    .expect("inline commands still parse after --");
    assert_eq!(
        args.cmd,
        vec![
            "/bin/sh".to_owned(),
            "-c".to_owned(),
            "cp a.txt b.txt".to_owned()
        ]
    );

    let args =
        RunArgs::try_parse_from(["run", "--pipeline", "evaluate"]).expect("pipeline target parses");
    assert!(args.pipeline);
    assert_eq!(args.cmd, vec!["evaluate".to_owned()]);

    let args = RunArgs::try_parse_from(["run", "--all-pipelines", "ignored"])
        .expect("all-pipelines target parses");
    assert!(args.all_pipelines);
    assert_eq!(args.cmd, vec!["ignored".to_owned()]);

    let args = RunArgs::try_parse_from(["run", "-R", "pipelines.train"])
        .expect("recursive short flag parses");
    assert!(args.recursive);
    assert_eq!(args.cmd, vec!["pipelines.train".to_owned()]);

    let args = RunArgs::try_parse_from(["run", "--dry"]).expect("dry alias parses");
    assert!(args.dry_run);

    let args = RunArgs::try_parse_from(["run", "-i", "train"]).expect("interactive parses");
    assert!(args.interactive);
    assert_eq!(args.cmd, vec!["train".to_owned()]);

    let args = RunArgs::try_parse_from(["run", "--no-commit", "train"]).expect("no-commit parses");
    assert!(args.no_commit);
    assert_eq!(args.cmd, vec!["train".to_owned()]);

    let args = RunArgs::try_parse_from(["run", "--force-downstream", "train"])
        .expect("force-downstream parses");
    assert!(args.force_downstream);
    assert_eq!(args.cmd, vec!["train".to_owned()]);

    let err = RunArgs::try_parse_from(["run", "--single-item", "--downstream", "train"])
        .expect_err("exclusive target modes conflict");
    assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);

    let err = RunArgs::try_parse_from(["run", "--cache-only", "--no-run-cache"])
        .expect_err("cache-only conflicts with no-run-cache");
    assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);

    #[cfg(feature = "watch")]
    {
        let err = RunArgs::try_parse_from(["run", "--cache-only", "--watch"])
            .expect_err("replay cannot watch for stage execution");
        assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);
    }
}

#[test]
fn interactive_answer_accepts_only_yes() {
    assert!(interactive_answer_is_yes("y\n"));
    assert!(interactive_answer_is_yes("yes"));
    assert!(interactive_answer_is_yes("YES"));
    assert!(!interactive_answer_is_yes(""));
    assert!(!interactive_answer_is_yes("n"));
    assert!(!interactive_answer_is_yes("anything else"));
}

#[test]
fn target_stage_defaults_to_upstream_closure() {
    let mut args = yaml_base_args();
    args.cmd = vec!["evaluate".to_owned()];

    let selected = selected_stage_names(&args, target_selection_yaml());

    assert_eq!(
        selected,
        BTreeSet::from([
            "prepare".to_owned(),
            "train_a".to_owned(),
            "evaluate".to_owned()
        ])
    );
}

#[test]
fn single_item_target_selects_only_named_stage() {
    let mut args = yaml_base_args();
    args.single_item = true;
    args.cmd = vec!["evaluate".to_owned()];

    let selected = selected_stage_names(&args, target_selection_yaml());

    assert_eq!(selected, BTreeSet::from(["evaluate".to_owned()]));
}

#[test]
fn downstream_target_selects_target_and_consumers() {
    let mut args = yaml_base_args();
    args.downstream = true;
    args.cmd = vec!["train_a".to_owned()];

    let selected = selected_stage_names(&args, target_selection_yaml());

    assert_eq!(
        selected,
        BTreeSet::from([
            "train_a".to_owned(),
            "evaluate".to_owned(),
            "archive".to_owned()
        ])
    );
}

#[test]
fn pipeline_target_selects_connected_component() {
    let mut args = yaml_base_args();
    args.pipeline = true;
    args.cmd = vec!["evaluate".to_owned()];

    let selected = selected_stage_names(&args, target_selection_yaml());

    assert_eq!(
        selected,
        BTreeSet::from([
            "prepare".to_owned(),
            "train_a".to_owned(),
            "train_b".to_owned(),
            "evaluate".to_owned(),
            "archive".to_owned()
        ])
    );
}

#[test]
fn glob_targets_match_stage_names_before_closure() {
    let mut args = yaml_base_args();
    args.glob = true;
    args.cmd = vec!["train_*".to_owned()];

    let selected = selected_stage_names(&args, target_selection_yaml());

    assert_eq!(
        selected,
        BTreeSet::from([
            "prepare".to_owned(),
            "train_a".to_owned(),
            "train_b".to_owned()
        ])
    );
}

#[test]
fn all_pipelines_ignores_positional_targets() {
    let mut args = yaml_base_args();
    args.all_pipelines = true;
    args.cmd = vec!["evaluate".to_owned()];
    let workflow = yaml::parse(target_selection_yaml()).expect("workflow parses");
    let graph = Graph::build(&workflow.stages).expect("graph builds");

    let selected = filter_stages(&args, &workflow, &graph).expect("filter resolves");

    assert!(selected.is_none());
}

#[test]
fn dotted_target_selects_effective_stage_name() {
    let workflow = workflow_with_effective_stages(&["models.train"]);
    let mut args = yaml_base_args();
    args.cmd = vec!["models.train".to_owned()];

    let selected = selected_stage_names_from_workflow(&args, &workflow);

    assert_eq!(selected, BTreeSet::from(["models.train".to_owned()]));
}

#[test]
fn dvc_path_target_selects_prefixed_stage_name() {
    let workflow = workflow_with_effective_stages(&["models.train"]);
    let mut args = yaml_base_args();
    args.cmd = vec!["models/dvc.yaml:train".to_owned()];

    let selected = selected_stage_names_from_workflow(&args, &workflow);

    assert_eq!(selected, BTreeSet::from(["models.train".to_owned()]));
}

#[test]
fn dvc_path_glob_targets_stages_from_that_workflow_file() {
    let workflow =
        workflow_with_effective_stages(&["models.train_a", "models.train_b", "eval.train_a"]);
    let mut args = yaml_base_args();
    args.glob = true;
    args.cmd = vec!["models/dvc.yaml:train_*".to_owned()];

    let selected = selected_stage_names_from_workflow(&args, &workflow);

    assert_eq!(
        selected,
        BTreeSet::from(["models.train_a".to_owned(), "models.train_b".to_owned()])
    );
}

/// Yaml mode without a yaml file and without inline flags
/// surfaces a configuration error rather than panicking or
/// falling through to the phase-1 path.
#[tokio::test(flavor = "multi_thread")]
async fn no_yaml_and_no_inline_flags_reports_config_error() {
    let (_lock, _guard) = EnabledGuard::new();
    let tmp = TempDir::new().unwrap();
    let args = yaml_base_args();
    let err = run_in(&args, tmp.path(), OutputMode::Text)
        .await
        .expect_err("no yaml and no inline flags must error");
    assert!(
        matches!(err, CrabError::Configuration { .. }),
        "wrong variant: {err}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn sole_workflow_file_keeps_discovery_target_identity() {
    for file in [
        "crab.yaml",
        "only.workflow.yaml",
        "nested/crab.yaml",
        "nested/only.workflow.yaml",
    ] {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "stages:\n  report:\n    cmd: echo report\n").unwrap();
        let mut args = yaml_base_args();
        args.dry_run = true;
        args.cmd = vec![format!("{file}:report")];
        run_with_yaml(
            &args,
            tmp.path(),
            &[path],
            OutputMode::Text,
            &Config::default(),
            RunInvocationOptions::default(),
        )
        .await
        .unwrap();
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn yaml_cache_only_missing_lockfile_never_runs_stage() {
    let tmp = TempDir::new().unwrap();
    let yaml_path = tmp.path().join("crab.yaml");
    fs::write(
        &yaml_path,
        "stages:\n  build:\n    cmd: \"printf executed > marker\"\n    outs:\n      - marker\n",
    )
    .unwrap();
    let mut args = yaml_base_args();
    args.cache_only = true;
    let result = run_with_yaml(
        &args,
        tmp.path(),
        &[yaml_path],
        OutputMode::Text,
        &Config::default(),
        RunInvocationOptions::default(),
    )
    .await;
    assert!(
        matches!(result, Err(CrabError::StageCacheMiss { .. })),
        "{result:?}"
    );
    assert!(!tmp.path().join("marker").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn yaml_cache_only_replays_recorded_selection_without_live_inputs_or_hooks() {
    let tmp = TempDir::new().unwrap();
    let yaml_path = tmp.path().join("crab.yaml");
    fs::write(&yaml_path, "stages:\n  build:\n    cmd: 'false'\n    deps: [missing-input]\n    side_effects: true\n    on_cache_hit: 'false'\n  other:\n    cmd: 'false'\n").unwrap();
    let entry = StageCacheEntry {
        schema_version: crate::workflow::cache::ENTRY_SCHEMA_VERSION,
        stage_hash: StageHash([17; 32]),
        stage_name: "build".into(),
        cmd: crate::workflow::cache::CachedCmd::Shell {
            shell: "previous-command".into(),
        },
        outs: Vec::new(),
        metrics: Vec::new(),
        plots: Vec::new(),
        executed_at: "2026-09-07T00:00:00.000Z".into(),
        duration_ms: 0,
        exec_id: None,
        attempts: 1,
        host_fingerprint: "test".into(),
    };
    let mut lockfile = Lockfile::default();
    lockfile
        .upsert(&entry, Vec::new(), BTreeMap::new(), BTreeMap::new())
        .unwrap();
    let lock_path = tmp.path().join("crab.lock");
    lockfile.save(&lock_path).unwrap();
    let recorded_bytes = fs::read(&lock_path).unwrap();
    let cache_root = tmp.path().join(".crab/cache");
    crate::workflow::cache::write_local(&cache_root, &entry).unwrap();
    let mut args = yaml_base_args();
    args.cache_only = true;
    args.no_wait = true;
    args.cmd = vec!["build".into()];
    let owner = SchedulerLock::acquire(
        &tmp.path().join(".crab/workflow"),
        std::time::Duration::ZERO,
    )
    .await
    .unwrap();
    let replay = run_with_yaml(
        &args,
        tmp.path(),
        std::slice::from_ref(&yaml_path),
        OutputMode::Text,
        &Config::default(),
        RunInvocationOptions::default(),
    )
    .await;
    assert!(
        matches!(replay, Err(CrabError::WorkflowLockTimeout { .. })),
        "{replay:?}"
    );
    drop(owner);
    run_with_yaml(
        &args,
        tmp.path(),
        &[yaml_path],
        OutputMode::Text,
        &Config::default(),
        RunInvocationOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(fs::read(&lock_path).unwrap(), recorded_bytes);
    assert!(!tmp.path().join(".crab/workflow/runs").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn yaml_cache_replay_anchors_artifacts_to_repository_root() {
    // Other tests change and remove the process cwd. A child owns this
    // fixture's ancestor until every replay assertion has completed.
    const CHILD: &str = "CRAB_TEST_WORKFLOW_CACHE_REPLAY_CHILD";
    let Some(completed) = std::env::var_os(CHILD) else {
        let root = TempDir::new().unwrap();
        let completed = root.path().join("completed");
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "cmd::run::tests::yaml_cache_replay_anchors_artifacts_to_repository_root",
                "--nocapture",
            ])
            .current_dir(root.path())
            .env(CHILD, &completed)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "cache replay child failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(completed.is_file(), "cache replay child did not complete");
        return;
    };

    // Both possible destinations stay inside this disposable fixture. No
    // process-wide cwd mutation is needed to expose the wrong-root write.
    let cwd = std::env::current_dir().unwrap();
    let fixture = tempfile::Builder::new()
        .prefix("replay-root-")
        .tempdir_in(&cwd)
        .unwrap();
    let repo_root = fixture.path().join("repo");
    fs::create_dir(&repo_root).unwrap();
    let relative = PathBuf::from(fixture.path().file_name().unwrap()).join("nested/output");
    let bytes = b"repository-owned artifact";
    let hash = format!("b3:{}", blake3::hash(bytes).to_hex());
    let mut outs = Vec::new();
    for (suffix, kind) in [
        ("file", OutKind::File),
        ("stdout", OutKind::Stdout),
        ("directory", OutKind::Directory),
    ] {
        let path = relative.join(suffix);
        let target = repo_root.join(&path);
        let manifest = if kind == OutKind::Directory {
            fs::create_dir_all(&target).unwrap();
            fs::write(target.join("child"), bytes).unwrap();
            Some(vec![crate::workflow::cache::TreeManifestEntry {
                path: "child".into(),
                kind: "file".into(),
                hash: hash.clone(),
                size: bytes.len() as u64,
                mode: 0o644,
            }])
        } else {
            fs::create_dir_all(target.parent().unwrap()).unwrap();
            fs::write(&target, bytes).unwrap();
            None
        };
        let output_hash = if kind == OutKind::Directory {
            let tree_hash =
                crate::workflow::hasher::hash_tree_entries(&[crate::workflow::hasher::TreeEntry {
                    path: "child".into(),
                    kind: crate::workflow::hasher::TreeEntryKind::File,
                    file_hash: *blake3::hash(bytes).as_bytes(),
                    size: bytes.len() as u64,
                    mode: 0o644,
                }]);
            format!("b3:{}", hex_lower(&tree_hash))
        } else {
            hash.clone()
        };
        outs.push(crate::workflow::cache::CachedOut {
            path,
            kind,
            push: true,
            remote: None,
            file_hash: output_hash,
            size: bytes.len() as u64,
            mode: 0o644,
            tree_manifest: manifest,
        });
    }
    let mut entry = StageCacheEntry {
        schema_version: crate::workflow::cache::ENTRY_SCHEMA_VERSION,
        stage_hash: StageHash([19; 32]),
        stage_name: "build".into(),
        cmd: crate::workflow::cache::CachedCmd::Shell {
            shell: "false".into(),
        },
        outs,
        metrics: Vec::new(),
        plots: Vec::new(),
        executed_at: "2026-09-07T00:00:00.000Z".into(),
        duration_ms: 0,
        exec_id: None,
        attempts: 1,
        host_fingerprint: "test".into(),
    };
    let cache_root = repo_root.join(".crab/cache");
    crate::workflow::cache::store_local_xorbs(&cache_root, &entry.outs, Some(&repo_root)).unwrap();
    crate::workflow::cache::write_local(&cache_root, &entry).unwrap();
    fs::remove_dir_all(repo_root.join(&relative)).unwrap();
    let mut lockfile = Lockfile::default();
    lockfile
        .upsert(&entry, Vec::new(), BTreeMap::new(), BTreeMap::new())
        .unwrap();
    lockfile.save(&repo_root.join("crab.lock")).unwrap();
    let yaml_path = repo_root.join("crab.yaml");
    fs::write(
        &yaml_path,
        "stages:\n  build:\n    cmd: 'false'\n    deps: [missing-input]\n",
    )
    .unwrap();
    let mut args = yaml_base_args();
    args.cache_only = true;
    run_with_yaml(
        &args,
        &repo_root,
        std::slice::from_ref(&yaml_path),
        OutputMode::Text,
        &Config::default(),
        RunInvocationOptions::default(),
    )
    .await
    .unwrap();
    assert!(
        !cwd.join(&relative).exists(),
        "replay wrote into process cwd"
    );
    for suffix in ["file", "stdout", "directory/child"] {
        assert_eq!(
            fs::read(repo_root.join(&relative).join(suffix)).unwrap(),
            bytes
        );
    }

    // A cache entry may reuse verified output bytes when content-cache
    // objects have been evicted. A mode change forces that read path.
    fs::remove_dir_all(cache_root.join("xorbs")).unwrap();
    entry.outs[0].mode = 0o600;
    crate::workflow::cache::write_local(&cache_root, &entry).unwrap();
    run_with_yaml(
        &args,
        &repo_root,
        std::slice::from_ref(&yaml_path),
        OutputMode::Text,
        &Config::default(),
        RunInvocationOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(
        fs::read(repo_root.join(&relative).join("file")).unwrap(),
        bytes
    );

    fs::write(repo_root.join(&relative).join("file"), b"local edit").unwrap();
    args.no_overwrite = true;
    let replay = run_with_yaml(
        &args,
        &repo_root,
        &[yaml_path],
        OutputMode::Text,
        &Config::default(),
        RunInvocationOptions::default(),
    )
    .await;
    assert!(
        matches!(replay, Err(CrabError::StageOverwriteConflict { .. })),
        "{replay:?}"
    );
    assert_eq!(
        fs::read(repo_root.join(&relative).join("file")).unwrap(),
        b"local edit"
    );
    assert!(!cwd.join(&relative).exists());
    fs::write(PathBuf::from(completed), b"complete").unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn yaml_cache_push_requires_a_configured_remote() {
    let (_lock, _guard) = EnabledGuard::new();
    let tmp = TempDir::new().unwrap();
    fs::write(
        tmp.path().join("crab.yaml"),
        "stages:\n  train:\n    cmd: \"true\"\n",
    )
    .unwrap();

    let mut args = yaml_base_args();
    args.cache_push = true;
    let error = run_in(&args, tmp.path(), OutputMode::Text)
        .await
        .expect_err("yaml cache push must not silently skip remote publication");
    assert!(
        matches!(
            &error,
            CrabError::Configuration { key, .. } if key == "workflow_remote_required"
        ),
        "wrong variant: {error:?}"
    );
}

/// Single-stage-from-yaml: `crab data run <stage>` with a valid
/// `crab.yaml`. Runs the one named stage, which cascades
/// through the usual executor path and materializes its out.
#[tokio::test(flavor = "multi_thread")]
async fn yaml_single_stage_runs_named_stage() {
    let (_lock, _guard) = EnabledGuard::new();
    let tmp = TempDir::new().unwrap();
    let prev_cwd = std::env::current_dir().unwrap();
    std::env::set_current_dir(tmp.path()).unwrap();

    // Seed the dep and write a minimal yaml that cp's it.
    fs::write(tmp.path().join("a.txt"), b"yaml-payload").unwrap();
    let yaml = format!(
        "stages:\n  copy:\n    cmd:\n      argv: [\"/bin/cp\", \"{src}\", \"{dst}\"]\n    deps:\n      - a.txt\n    outs:\n      - b.txt\n",
        src = tmp.path().join("a.txt").to_string_lossy(),
        dst = tmp.path().join("b.txt").to_string_lossy(),
    );
    fs::write(tmp.path().join("crab.yaml"), yaml).unwrap();

    let mut args = yaml_base_args();
    args.cmd = vec!["copy".into()];

    let result = run_in(&args, tmp.path(), OutputMode::Text).await;
    std::env::set_current_dir(&prev_cwd).unwrap();
    result.expect("yaml single-stage run succeeds");

    assert_eq!(
        fs::read(tmp.path().join("b.txt")).unwrap(),
        b"yaml-payload".to_vec(),
        "named stage produced its out"
    );

    // Lockfile must have been written with the one stage.
    let lock_path = tmp.path().join("crab.lock");
    assert!(lock_path.exists(), "yaml mode writes crab.lock");
}

#[tokio::test(flavor = "multi_thread")]
async fn yaml_hermetic_stage_executes_or_reports_unsupported_backend() {
    let (_lock, _guard) = EnabledGuard::new();
    let tmp = TempDir::new().unwrap();
    let prev_cwd = std::env::current_dir().unwrap();
    std::env::set_current_dir(tmp.path()).unwrap();

    fs::write(tmp.path().join("a.txt"), b"yaml-hermetic").unwrap();
    let yaml = format!(
        "stages:\n  copy:\n    hermetic: true\n    cmd:\n      argv: [\"/bin/cp\", \"{src}\", \"{dst}\"]\n    deps:\n      - a.txt\n    outs:\n      - b.txt\n",
        src = tmp.path().join("a.txt").to_string_lossy(),
        dst = tmp.path().join("b.txt").to_string_lossy(),
    );
    fs::write(tmp.path().join("crab.yaml"), yaml).unwrap();

    let mut args = yaml_base_args();
    args.cmd = vec!["copy".into()];
    let result = run_in_with_options(
        &args,
        tmp.path(),
        OutputMode::Text,
        RunInvocationOptions {
            child_output: OutputMirroring::None,
            ..RunInvocationOptions::default()
        },
    )
    .await;
    std::env::set_current_dir(&prev_cwd).unwrap();

    if cfg!(target_os = "macos") && Path::new("/usr/bin/sandbox-exec").is_file() {
        result.expect("yaml hermetic stage should execute through the sandbox");
        assert_eq!(
            fs::read(tmp.path().join("b.txt")).unwrap(),
            b"yaml-hermetic"
        );
    } else {
        assert!(matches!(result, Err(CrabError::Configuration { .. })));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn yaml_dag_dry_run_does_not_execute_or_write_lockfile() {
    let (_lock, _guard) = EnabledGuard::new();
    let tmp = TempDir::new().unwrap();
    let prev_cwd = std::env::current_dir().unwrap();
    std::env::set_current_dir(tmp.path()).unwrap();

    fs::write(
        tmp.path().join("crab.yaml"),
        r#"stages:
  write:
    cmd: "printf 'nope\n' > out.txt"
    outs:
      - out.txt
"#,
    )
    .unwrap();

    let mut args = yaml_base_args();
    args.dry_run = true;
    let result = run_in(&args, tmp.path(), OutputMode::Text).await;
    std::env::set_current_dir(&prev_cwd).unwrap();

    result.expect("dry-run plan succeeds");
    assert!(
        !tmp.path().join("out.txt").exists(),
        "dry run must not execute stage commands"
    );
    assert!(
        !tmp.path().join("crab.lock").exists(),
        "dry run must not write the lockfile"
    );
}

/// Multi-stage DAG with `--keep-going`: stage a fails, its
/// downstream stage b is marked not_started, but unrelated
/// stage c still runs. Exit is non-zero overall; c's out is
/// materialized.
#[tokio::test(flavor = "multi_thread")]
async fn dag_keep_going_runs_unrelated_branch_on_failure() {
    let (_lock, _guard) = EnabledGuard::new();
    let tmp = TempDir::new().unwrap();
    let prev_cwd = std::env::current_dir().unwrap();
    std::env::set_current_dir(tmp.path()).unwrap();

    fs::write(tmp.path().join("c-input.txt"), b"unrelated").unwrap();

    // Stage 'a' (fails) → 'b' (depends on a.out, blocked).
    // Stage 'c' is independent and should succeed under keep-going.
    let yaml = format!(
        r#"stages:
  a:
    cmd:
      argv: ["/bin/sh", "-c", "exit 13"]
    outs:
      - a.out
  b:
    cmd:
      argv: ["/bin/cp", "a.out", "b.out"]
    deps:
      - a.out
    outs:
      - b.out
  c:
    cmd:
      argv: ["/bin/cp", "{src}", "{dst}"]
    deps:
      - c-input.txt
    outs:
      - c.out
"#,
        src = tmp.path().join("c-input.txt").to_string_lossy(),
        dst = tmp.path().join("c.out").to_string_lossy(),
    );
    fs::write(tmp.path().join("crab.yaml"), yaml).unwrap();

    let mut args = yaml_base_args();
    args.keep_going = true;

    let result = run_in(&args, tmp.path(), OutputMode::Text).await;
    std::env::set_current_dir(&prev_cwd).unwrap();

    // Overall run reports failure (stage a died), but c still
    // completed — its out is on disk.
    assert!(
        result.is_err(),
        "dag run with failed stage must surface failure"
    );
    assert!(
        tmp.path().join("c.out").exists(),
        "unrelated branch must complete under --keep-going: {:?}",
        fs::read_dir(tmp.path())
            .map(|it| it
                .filter_map(|e| e.ok().map(|e| e.file_name()))
                .collect::<Vec<_>>())
            .unwrap_or_default()
    );
    assert!(
        !tmp.path().join("b.out").exists(),
        "downstream of failed stage must not run"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn force_downstream_reexecutes_descendant_cache_hit_after_upstream_change() {
    let (_lock, _guard) = EnabledGuard::new();
    let tmp = TempDir::new().unwrap();
    let prev_cwd = std::env::current_dir().unwrap();
    std::env::set_current_dir(tmp.path()).unwrap();

    fs::write(tmp.path().join("trigger.txt"), b"v1").unwrap();
    fs::write(
        tmp.path().join("crab.yaml"),
        r#"stages:
  a:
    cmd: |
      n=$(cat counter-a 2>/dev/null || echo 0)
      n=$((n + 1))
      printf '%s\n' "$n" > counter-a
      printf 'stable\n' > a.txt
    deps:
      - trigger.txt
    outs:
      - a.txt
  b:
    cmd: |
      n=$(cat counter-b 2>/dev/null || echo 0)
      n=$((n + 1))
      printf '%s\n' "$n" > counter-b
      cp a.txt b.txt
    deps:
      - a.txt
    outs:
      - b.txt
"#,
    )
    .unwrap();

    let args = yaml_base_args();
    let first = run_in(&args, tmp.path(), OutputMode::Text).await;
    if let Err(err) = first {
        std::env::set_current_dir(&prev_cwd).unwrap();
        panic!("first dag run succeeds: {err}");
    }
    assert_eq!(
        fs::read_to_string(tmp.path().join("counter-b")).unwrap(),
        "1\n"
    );

    fs::write(tmp.path().join("trigger.txt"), b"v2").unwrap();
    let mut force_downstream_args = yaml_base_args();
    force_downstream_args.force_downstream = true;
    let second = run_in(&force_downstream_args, tmp.path(), OutputMode::Text).await;
    std::env::set_current_dir(&prev_cwd).unwrap();

    second.expect("--force-downstream run succeeds");
    assert_eq!(
        fs::read_to_string(tmp.path().join("counter-a")).unwrap(),
        "2\n"
    );
    assert_eq!(
        fs::read_to_string(tmp.path().join("counter-b")).unwrap(),
        "2\n"
    );
}
