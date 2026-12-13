use super::*;
use crate::metrics::test_support::TestWorkflowMetrics as Metrics;
use crate::stage::{Cmd, Dep, Out, OutKind, Stage, StageName};
use std::collections::BTreeMap;
use tempfile::TempDir;

fn make_resolved(stage: Stage) -> ResolvedStage {
    let cmd = stage.cmd.clone();
    let env = stage.env.clone();
    let outs = stage.outs.clone();
    ResolvedStage {
        stage,
        dep_hashes: BTreeMap::new(),
        params: BTreeMap::new(),
        env,
        cmd,
        outs,
    }
}

#[test]
fn admission_preserves_hashes_without_external_locations_or_fingerprints() {
    let url = "https://example.test/data?token=synthetic-test-secret";
    let mut stage = Stage::new(
        StageName::parse("train").unwrap(),
        Cmd::Argv(vec!["runtime".into()]),
    );
    stage.deps = vec![
        Dep::Url {
            url: url.into(),
            digest: None,
        },
        Dep::Url {
            url: "https://example.test/same-data".into(),
            digest: None,
        },
    ];
    let mut resolved = make_resolved(stage);
    resolved.dep_hashes = BTreeMap::from([
        (url.into(), [1; 32]),
        ("https://example.test/same-data".into(), [1; 32]),
        ("dataset".into(), [2; 32]),
        ("prepare:features.csv".into(), [3; 32]),
    ]);
    let facts: Vec<_> = admitted_inputs(&resolved).collect();
    assert_eq!(
        facts,
        vec![
            (Some("dataset".into()), [2; 32]),
            (None, [1; 32]),
            (Some("prepare:features.csv".into()), [3; 32])
        ]
    );
}

fn test_cfg(tmp: &TempDir) -> ExecutorConfig {
    ExecutorConfig {
        workflow_root: tmp.path().join(".crab/workflow"),
        cache_root: tmp.path().join(".crab/cache"),
        graceful_shutdown: Duration::from_millis(200),
        stderr_tail_bytes: 1024,
        child_output: OutputMirroring::Stdio,
        external_kill_path: None,
        child_started: None,
        max_outs_per_stage: 10_000,
        default_max_out_bytes: None,
        host_fingerprint: "test-host".to_owned(),
        working_dir: None,
        metrics: None,
        cache_push: false,
        no_run_cache: false,
        no_commit: false,
        remote_store: None,
        remote_prefix: None,
        remote_primary_fallback_store: None,
        remote_primary_fallback_prefix: None,
        remote_artifact_stores: None,
        remote_aliases: BTreeMap::new(),
        min_cache_headroom: crate::cache::DEFAULT_MIN_CACHE_HEADROOM_BYTES,
        allow_checkpoints: false,
        checkpoint_control_dir: None,
        checkpoint_run_id: None,
        checkpoint_token: None,
    }
}

fn copy_cmd(src: &Path, dest: &Path) -> Cmd {
    #[cfg(windows)]
    {
        Cmd::Shell(format!("type {} > {}", src.display(), dest.display()))
    }
    #[cfg(not(windows))]
    {
        Cmd::Argv(vec![
            "/bin/cp".into(),
            src.to_string_lossy().into_owned(),
            dest.to_string_lossy().into_owned(),
        ])
    }
}

fn copy_and_append_cmd(src: &Path, dest: &Path, marker: &Path) -> Cmd {
    #[cfg(windows)]
    {
        Cmd::Shell(format!(
            "type {} > {} && echo run>>{}",
            src.display(),
            dest.display(),
            marker.display()
        ))
    }
    #[cfg(not(windows))]
    {
        Cmd::Shell(format!(
            "cp '{}' '{}' && printf 'run\\n' >> '{}'",
            src.display(),
            dest.display(),
            marker.display()
        ))
    }
}

fn timeout_cmd() -> Cmd {
    #[cfg(windows)]
    {
        Cmd::Shell("ping -n 10 127.0.0.1 > NUL".into())
    }
    #[cfg(not(windows))]
    {
        Cmd::Shell("trap '' TERM; sleep 30".into())
    }
}

/// Same as [`test_cfg`] but wires in a fresh [`Metrics`] so
/// counter-assertions can read back the bumped values.
fn test_cfg_with_metrics(tmp: &TempDir) -> (ExecutorConfig, Arc<Metrics>) {
    let metrics = Arc::new(Metrics::new());
    let cfg = ExecutorConfig {
        metrics: Some(metrics.clone()),
        ..test_cfg(tmp)
    };
    (cfg, metrics)
}

fn open_journal(tmp: &TempDir, run_id: Uuid) -> Journal {
    let path = tmp
        .path()
        .join(".crab/workflow/runs")
        .join(run_id.to_string())
        .join("journal.db");
    let j = Journal::open(&path).unwrap();
    j.insert_run_start(run_id, env!("CARGO_PKG_VERSION"), "test-host")
        .unwrap();
    j
}

fn prepare_stage(j: &Journal, run_id: Uuid, stage_name: &str) {
    j.insert_stage_start(run_id, stage_name).unwrap();
    j.transition(run_id, stage_name, 1, StageState::Resolved, "{}")
        .unwrap();
}

#[test]
fn failure_payload_records_hermetic_violation_details() {
    let tmp = TempDir::new().unwrap();
    let run_id = Uuid::now_v7();
    let j = open_journal(&tmp, run_id);
    prepare_stage(&j, run_id, "copy");
    let err = CrabError::WorkflowHermeticViolation {
        stage: "copy".to_owned(),
        path: PathBuf::from("outside.txt"),
    };

    record_failure(&j, run_id, "copy", 1, &err);

    let row = j.latest_stage_row(run_id, "copy").unwrap().unwrap();
    let payload: serde_json::Value = serde_json::from_str(&row.payload_json).unwrap();
    assert_eq!(payload["reason"], "hermetic_violation");
    assert_eq!(payload["violation_stage"], "copy");
    assert_eq!(payload["violation_path"], "outside.txt");
    assert_eq!(payload["timed_out"], false);
    assert_eq!(payload["exit_code"], serde_json::Value::Null);
    assert_eq!(payload["signal"], serde_json::Value::Null);
}

#[tokio::test(flavor = "multi_thread")]
async fn happy_path_commits_entry() {
    let tmp = TempDir::new().unwrap();
    let src = tmp.path().join("src.txt");
    std::fs::write(&src, b"hello").unwrap();
    let dest = tmp.path().join("dest.txt");

    let stage = Stage {
        outs: vec![Out::new(dest.clone(), OutKind::File)],
        ..Stage::new(StageName::parse("copy").unwrap(), copy_cmd(&src, &dest))
    };
    let resolved = make_resolved(stage);
    let cfg = test_cfg(&tmp);
    let run_id = Uuid::now_v7();
    let j = open_journal(&tmp, run_id);
    prepare_stage(&j, run_id, "copy");

    let entry = run_local(&resolved, &cfg, &j, run_id, 1).await.unwrap();

    assert_eq!(entry.stage_name, "copy");
    assert_eq!(entry.outs.len(), 1);
    assert_eq!(entry.outs[0].path, dest);
    assert_eq!(entry.outs[0].size, 5);
    assert!(entry.outs[0].file_hash.starts_with("b3:"));

    // On-disk entry readable and matches in memory.
    let reread = read_local(&cfg.cache_root, &entry.stage_hash)
        .unwrap()
        .unwrap();
    assert_eq!(reread, entry);

    // Journal should show no non-committed stages.
    assert!(j.stages_not_committed(run_id).unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn shell_list_runs_each_command_with_fresh_shell_state() {
    let tmp = TempDir::new().unwrap();
    std::fs::create_dir(tmp.path().join("subdir")).unwrap();

    let stage = Stage {
        outs: vec![Out::new(PathBuf::from("pwd.txt"), OutKind::File)],
        ..Stage::new(
            StageName::parse("steps").unwrap(),
            Cmd::ShellList(vec![
                "cd subdir".to_owned(),
                "printf root > pwd.txt".to_owned(),
            ]),
        )
    };
    let resolved = make_resolved(stage);
    let mut cfg = test_cfg(&tmp);
    cfg.working_dir = Some(tmp.path().to_path_buf());
    let run_id = Uuid::now_v7();
    let j = open_journal(&tmp, run_id);
    prepare_stage(&j, run_id, "steps");

    run_local(&resolved, &cfg, &j, run_id, 1).await.unwrap();

    assert_eq!(
        std::fs::read_to_string(tmp.path().join("pwd.txt")).unwrap(),
        "root"
    );
    assert!(!tmp.path().join("subdir/pwd.txt").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn non_zero_exit_maps_to_stage_exec_failed() {
    let tmp = TempDir::new().unwrap();
    let stage = Stage::new(
        StageName::parse("fail").unwrap(),
        Cmd::Shell("exit 7".into()),
    );
    let resolved = make_resolved(stage);
    let cfg = test_cfg(&tmp);
    let run_id = Uuid::now_v7();
    let j = open_journal(&tmp, run_id);
    prepare_stage(&j, run_id, "fail");

    let err = run_local(&resolved, &cfg, &j, run_id, 1)
        .await
        .expect_err("non-zero exit must fail");
    match err {
        CrabError::StageExecFailed { exit_code, .. } => assert_eq!(exit_code, 7),
        other => panic!("wrong variant: {other}"),
    }

    // Failed transition recorded.
    let rows = j.stages_not_committed(run_id).unwrap();
    assert!(rows.is_empty(), "Failed is terminal; no rows should remain");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn signal_termination_maps_to_stage_exec_signaled() {
    let tmp = TempDir::new().unwrap();
    let stage = Stage::new(
        StageName::parse("killed").unwrap(),
        // Self-signal SIGKILL to avoid a test-time flake around
        // waiting for an external signal source.
        Cmd::Shell("kill -9 $$".into()),
    );
    let resolved = make_resolved(stage);
    let cfg = test_cfg(&tmp);
    let run_id = Uuid::now_v7();
    let j = open_journal(&tmp, run_id);
    prepare_stage(&j, run_id, "killed");

    let err = run_local(&resolved, &cfg, &j, run_id, 1)
        .await
        .expect_err("signalled child must fail");
    assert!(
        matches!(err, CrabError::StageExecSignaled { signal: 9, .. }),
        "wrong variant: {err}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn timeout_maps_to_stage_exec_timeout() {
    let tmp = TempDir::new().unwrap();
    let mut stage = Stage::new(StageName::parse("timeout").unwrap(), timeout_cmd());
    stage.timeout = Some(Duration::from_millis(150));
    let resolved = make_resolved(stage);
    let cfg = test_cfg(&tmp);
    let run_id = Uuid::now_v7();
    let j = open_journal(&tmp, run_id);
    prepare_stage(&j, run_id, "timeout");

    let err = run_local(&resolved, &cfg, &j, run_id, 1)
        .await
        .expect_err("timeout must fail");
    assert!(
        matches!(err, CrabError::StageExecTimeout { .. }),
        "wrong variant: {err}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn missing_out_reports_stage_out_malformed() {
    let tmp = TempDir::new().unwrap();
    let stage = Stage {
        outs: vec![Out::new(
            tmp.path().join("never_created.txt"),
            OutKind::File,
        )],
        ..Stage::new(
            StageName::parse("nomaterials").unwrap(),
            Cmd::Shell("true".into()),
        )
    };
    let resolved = make_resolved(stage);
    let cfg = test_cfg(&tmp);
    let run_id = Uuid::now_v7();
    let j = open_journal(&tmp, run_id);
    prepare_stage(&j, run_id, "nomaterials");

    let err = run_local(&resolved, &cfg, &j, run_id, 1)
        .await
        .expect_err("missing out must fail");
    assert!(
        matches!(err, CrabError::StageOutMalformed { reason, .. } if reason.contains("missing")),
        "wrong variant or message: {err}"
    );
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn symlink_out_reports_stage_out_malformed() {
    use std::os::unix::fs::symlink;

    let tmp = TempDir::new().unwrap();
    let target = tmp.path().join("target.txt");
    std::fs::write(&target, b"x").unwrap();
    let symlink_path = tmp.path().join("out.txt");
    // Create the symlink before the run; stage declares it as
    // a file out and the hasher must reject it.
    symlink(&target, &symlink_path).unwrap();

    let stage = Stage {
        // persist: true so the pre-exec cleanup doesn't delete
        // the symlink we care about testing. Tests the rejection
        // that happens at hash time, not cleanup time.
        persist: true,
        outs: vec![Out::new(symlink_path.clone(), OutKind::File)],
        ..Stage::new(StageName::parse("sym").unwrap(), Cmd::Shell("true".into()))
    };
    let resolved = make_resolved(stage);
    let cfg = test_cfg(&tmp);
    let run_id = Uuid::now_v7();
    let j = open_journal(&tmp, run_id);
    prepare_stage(&j, run_id, "sym");

    let err = run_local(&resolved, &cfg, &j, run_id, 1)
        .await
        .expect_err("symlink out must fail");
    assert!(
        matches!(err, CrabError::StageOutMalformed { reason, .. } if reason.contains("symlink")),
        "wrong variant: {err}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn journal_records_happy_path_transitions_in_order() {
    use rusqlite::Connection;

    let tmp = TempDir::new().unwrap();
    let src = tmp.path().join("src.txt");
    std::fs::write(&src, b"x").unwrap();
    let dest = tmp.path().join("dest.txt");

    let stage = Stage {
        outs: vec![Out::new(dest.clone(), OutKind::File)],
        ..Stage::new(StageName::parse("cp").unwrap(), copy_cmd(&src, &dest))
    };
    let resolved = make_resolved(stage);
    let cfg = test_cfg(&tmp);
    let run_id = Uuid::now_v7();
    let j = open_journal(&tmp, run_id);
    prepare_stage(&j, run_id, "cp");

    run_local(&resolved, &cfg, &j, run_id, 1).await.unwrap();

    // Read the final state; the stage should be `Committed`.
    let db_path = cfg
        .workflow_root
        .join("runs")
        .join(run_id.to_string())
        .join("journal.db");
    let conn = Connection::open(&db_path).unwrap();
    let state: i64 = conn
        .query_row(
            "SELECT state FROM stage_runs WHERE stage_name = 'cp' AND attempt = 1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        state,
        i64::from(StageState::Committed.sql_tag()),
        "final state must be Committed"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn pre_exec_cleanup_deletes_existing_out() {
    let tmp = TempDir::new().unwrap();
    let dest = tmp.path().join("dest.txt");
    std::fs::write(&dest, b"stale").unwrap();
    let src = tmp.path().join("src.txt");
    std::fs::write(&src, b"fresh").unwrap();

    let stage = Stage {
        outs: vec![Out::new(dest.clone(), OutKind::File)],
        ..Stage::new(StageName::parse("refresh").unwrap(), copy_cmd(&src, &dest))
    };
    let resolved = make_resolved(stage);
    let cfg = test_cfg(&tmp);
    let run_id = Uuid::now_v7();
    let j = open_journal(&tmp, run_id);
    prepare_stage(&j, run_id, "refresh");

    run_local(&resolved, &cfg, &j, run_id, 1).await.unwrap();

    // The stale file was deleted pre-spawn; the copy wrote fresh
    // bytes to the clean path.
    assert_eq!(std::fs::read(&dest).unwrap(), b"fresh");
}

#[tokio::test(flavor = "multi_thread")]
async fn persist_true_keeps_existing_out_alive_during_cleanup() {
    // If persist is true, the executor must not delete the
    // pre-existing file. We use `true` (no-op command) to
    // verify the file survives execution — then the stage
    // fails hashing because the no-op didn't produce anything
    // matching the declared out. Either the file is there at
    // hash time (test passes this assertion) or the test flakes.
    let tmp = TempDir::new().unwrap();
    let dest = tmp.path().join("dest.txt");
    std::fs::write(&dest, b"keep-me").unwrap();

    let stage = Stage {
        persist: true,
        outs: vec![Out::new(dest.clone(), OutKind::File)],
        ..Stage::new(StageName::parse("keep").unwrap(), Cmd::Shell("true".into()))
    };
    let resolved = make_resolved(stage);
    let cfg = test_cfg(&tmp);
    let run_id = Uuid::now_v7();
    let j = open_journal(&tmp, run_id);
    prepare_stage(&j, run_id, "keep");

    let entry = run_local(&resolved, &cfg, &j, run_id, 1)
        .await
        .expect("stage with persisted pre-existing out should hash cleanly");
    assert_eq!(entry.outs[0].size, b"keep-me".len() as u64);
    assert_eq!(std::fs::read(&dest).unwrap(), b"keep-me");
}

#[tokio::test(flavor = "multi_thread")]
async fn cache_hit_skips_child_execution() {
    let tmp = TempDir::new().unwrap();
    let src = tmp.path().join("src.txt");
    std::fs::write(&src, b"y").unwrap();
    let dest = tmp.path().join("dest.txt");
    let marker = tmp.path().join("executions.txt");

    let cfg = test_cfg(&tmp);

    let first_stage = Stage {
        deps: vec![Dep::Path(src.clone())],
        outs: vec![Out::new(dest.clone(), OutKind::File)],
        ..Stage::new(
            StageName::parse("hitme").unwrap(),
            copy_and_append_cmd(&src, &dest, &marker),
        )
    };
    let mut resolved_first = make_resolved(first_stage);
    resolved_first.dep_hashes.insert(
        src.to_string_lossy().into_owned(),
        *blake3::hash(b"y").as_bytes(),
    );
    let run_1 = Uuid::now_v7();
    let j1 = open_journal(&tmp, run_1);
    prepare_stage(&j1, run_1, "hitme");

    let entry_first = run_local(&resolved_first, &cfg, &j1, run_1, 1)
        .await
        .unwrap();

    let run_2 = Uuid::now_v7();
    let j2 = open_journal(&tmp, run_2);
    prepare_stage(&j2, run_2, "hitme");
    let entry_second = run_local(&resolved_first, &cfg, &j2, run_2, 1)
        .await
        .unwrap();
    assert_eq!(entry_second.stage_hash, entry_first.stage_hash);
    assert_eq!(std::fs::read_to_string(marker).unwrap().lines().count(), 1);
    assert_eq!(
        j2.admitted_inputs(run_2, "hitme", 1, 1).unwrap(),
        vec![(None, *blake3::hash(b"y").as_bytes())]
    );
    let row = j2.latest_stage_row(run_2, "hitme").unwrap().unwrap();
    assert_eq!(row.stage_hash, Some(entry_second.stage_hash.0));
    assert_eq!(row.state, StageState::LockfileUpdated);
}

#[tokio::test(flavor = "multi_thread")]
async fn nondeterministic_stage_runs_instead_of_cache_hit() {
    let tmp = TempDir::new().unwrap();
    let src = tmp.path().join("src.txt");
    let dest = tmp.path().join("dest.txt");
    let marker = tmp.path().join("marker.log");
    std::fs::write(&src, b"y").unwrap();

    let mut stage = Stage {
        deps: vec![Dep::Path(src.clone())],
        outs: vec![Out::new(dest.clone(), OutKind::File)],
        ..Stage::new(
            StageName::parse("always").unwrap(),
            copy_and_append_cmd(&src, &dest, &marker),
        )
    };
    stage.nondeterministic = true;

    let resolved = make_resolved(stage);
    let cfg = test_cfg(&tmp);

    let run_1 = Uuid::now_v7();
    let j1 = open_journal(&tmp, run_1);
    prepare_stage(&j1, run_1, "always");
    let first = run_local(&resolved, &cfg, &j1, run_1, 1).await.unwrap();

    let run_2 = Uuid::now_v7();
    let j2 = open_journal(&tmp, run_2);
    prepare_stage(&j2, run_2, "always");
    let second = run_local(&resolved, &cfg, &j2, run_2, 1).await.unwrap();

    assert_eq!(first.stage_hash, second.stage_hash);
    let expected = if cfg!(windows) {
        "run\r\nrun\r\n"
    } else {
        "run\nrun\n"
    };
    assert_eq!(std::fs::read_to_string(&marker).unwrap(), expected);
}

#[tokio::test(flavor = "multi_thread")]
async fn uncached_out_disables_stage_cache_reads_and_writes() {
    let tmp = TempDir::new().unwrap();
    let src = tmp.path().join("src.txt");
    std::fs::write(&src, b"y").unwrap();
    let dest = tmp.path().join("dest.txt");
    let mut uncached_out = Out::new(dest.clone(), OutKind::File);
    uncached_out.cache = false;

    let cfg = test_cfg(&tmp);
    let first_stage = Stage {
        outs: vec![uncached_out],
        ..Stage::new(StageName::parse("nocache").unwrap(), copy_cmd(&src, &dest))
    };
    let resolved_first = make_resolved(first_stage.clone());
    let run_1 = Uuid::now_v7();
    let j1 = open_journal(&tmp, run_1);
    prepare_stage(&j1, run_1, "nocache");

    let entry_first = run_local(&resolved_first, &cfg, &j1, run_1, 1)
        .await
        .unwrap();

    assert_eq!(entry_first.outs.len(), 1);
    assert!(
        read_local(&cfg.cache_root, &entry_first.stage_hash)
            .unwrap()
            .is_none()
    );

    let mut second = first_stage;
    second.cmd = Cmd::Shell("exit 99".into());
    let mut resolved_second = make_resolved(second);
    resolved_second.cmd = resolved_first.cmd.clone();
    let run_2 = Uuid::now_v7();
    let j2 = open_journal(&tmp, run_2);
    prepare_stage(&j2, run_2, "nocache");

    let err = run_local(&resolved_second, &cfg, &j2, run_2, 1)
        .await
        .expect_err("cache-disabled stage must execute instead of hitting cache");
    match err {
        CrabError::StageExecFailed { exit_code, .. } => assert_eq!(exit_code, 99),
        other => panic!("wrong variant: {other}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn push_false_out_keeps_local_cache_but_skips_remote_publish() {
    let tmp = TempDir::new().unwrap();
    let out_rel = PathBuf::from("local-only.txt");
    let out_path = tmp.path().join(&out_rel);
    let mut local_only = Out::new(out_rel.clone(), OutKind::File);
    local_only.push = false;

    let stage = Stage {
        outs: vec![local_only],
        ..Stage::new(
            StageName::parse("localonly").unwrap(),
            Cmd::Shell("printf x > local-only.txt".into()),
        )
    };
    let resolved = make_resolved(stage);
    let remote = Arc::new(crate::WorkflowStore::new(Arc::new(
        object_store::memory::InMemory::new(),
    )));
    let mut cfg = test_cfg(&tmp);
    cfg.working_dir = Some(tmp.path().to_path_buf());
    cfg.cache_push = true;
    cfg.remote_store = Some(remote.clone());
    cfg.remote_prefix = Some("org/repo".into());

    let run_id = Uuid::now_v7();
    let j = open_journal(&tmp, run_id);
    prepare_stage(&j, run_id, "localonly");

    let entry = run_local(&resolved, &cfg, &j, run_id, 1)
        .await
        .expect("push=false output should still execute and write local cache");

    assert!(
        read_local(&cfg.cache_root, &entry.stage_hash)
            .unwrap()
            .is_some()
    );
    assert!(!entry.remote_push_enabled());
    assert!(!entry.outs[0].push);

    std::fs::remove_file(&out_path).unwrap();
    let pulled = crate::cache::pull_remote(
        remote.as_ref(),
        "org/repo",
        &entry.stage_hash,
        &cfg.cache_root,
        Some(tmp.path()),
    )
    .await
    .unwrap();
    assert!(pulled.is_none());
    assert!(!out_path.exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn declared_output_remote_is_recorded_in_cache_entry() {
    let tmp = TempDir::new().unwrap();
    let mut out = Out::new(PathBuf::from("model.pkl"), OutKind::File);
    out.remote = Some("cold-storage".to_owned());

    let stage = Stage {
        outs: vec![out],
        ..Stage::new(
            StageName::parse("remoteout").unwrap(),
            Cmd::Shell("printf model > model.pkl".into()),
        )
    };
    let resolved = make_resolved(stage);
    let mut cfg = test_cfg(&tmp);
    cfg.working_dir = Some(tmp.path().to_path_buf());

    let run_id = Uuid::now_v7();
    let j = open_journal(&tmp, run_id);
    prepare_stage(&j, run_id, "remoteout");

    let entry = run_local(&resolved, &cfg, &j, run_id, 1)
        .await
        .expect("stage with output remote should execute");

    assert_eq!(entry.outs[0].remote.as_deref(), Some("cold-storage"));
}

#[tokio::test(flavor = "multi_thread")]
async fn remote_cache_pull_uses_primary_fallback_after_selected_miss() {
    let tmp = TempDir::new().unwrap();
    let out_rel = PathBuf::from("dest.txt");
    let out_path = tmp.path().join(&out_rel);
    std::fs::write(&out_path, b"r").unwrap();

    let stage = Stage {
        outs: vec![Out::new(out_rel.clone(), OutKind::File)],
        ..Stage::new(
            StageName::parse("remotehit").unwrap(),
            Cmd::Shell("exit 99".into()),
        )
    };
    let resolved = make_resolved(stage);
    let stage_hash = crate::hasher::compute(&resolved);
    let out_hash = *blake3::hash(b"r").as_bytes();
    let mut remote_entry = make_cache_entry("remotehit", &out_rel, out_hash);
    remote_entry.stage_hash = stage_hash;
    let (mut cfg, metrics) = test_cfg_with_metrics(&tmp);

    let replica = Arc::new(crate::WorkflowStore::new(Arc::new(
        object_store::memory::InMemory::new(),
    )));
    let primary = Arc::new(crate::WorkflowStore::new(Arc::new(
        object_store::memory::InMemory::new(),
    )));
    crate::cache::push_remote(primary.as_ref(), "org/repo", &remote_entry, &cfg.cache_root)
        .await
        .unwrap();
    std::fs::remove_file(&out_path).unwrap();

    cfg.working_dir = Some(tmp.path().to_path_buf());
    cfg.remote_store = Some(replica);
    cfg.remote_prefix = Some("org/repo".into());
    cfg.remote_primary_fallback_store = Some(primary);
    cfg.remote_primary_fallback_prefix = Some("org/repo".into());

    let run_id = Uuid::now_v7();
    let j = open_journal(&tmp, run_id);
    prepare_stage(&j, run_id, "remotehit");

    let entry = run_local(&resolved, &cfg, &j, run_id, 1)
        .await
        .expect("primary fallback remote hit must skip the failing command");

    assert_eq!(entry.stage_hash, stage_hash);
    assert_eq!(std::fs::read(&out_path).unwrap(), b"r");
    let snap = metrics.snapshot();
    assert_eq!(snap.workflow_stage_cache_hits_remote, 1);
    assert_eq!(snap.workflow_stages_executed, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn remote_cache_integrity_errors_do_not_fall_through_to_execution() {
    let tmp = TempDir::new().unwrap();
    let stage = Stage {
        outs: vec![Out::new(PathBuf::from("../escape.txt"), OutKind::File)],
        ..Stage::new(
            StageName::parse("remoteinvalid").unwrap(),
            Cmd::Shell("printf executed > executed.txt".into()),
        )
    };
    let resolved = make_resolved(stage);
    let stage_hash = crate::hasher::compute(&resolved);
    let mut remote_entry = make_cache_entry(
        "remoteinvalid",
        Path::new("../escape.txt"),
        *blake3::hash(b"r").as_bytes(),
    );
    remote_entry.stage_hash = stage_hash;
    let remote = Arc::new(crate::WorkflowStore::new(Arc::new(
        object_store::memory::InMemory::new(),
    )));
    let hash = stage_hash.as_hex();
    let manifest_path = object_store::path::Path::from(format!(
        "org/repo/workflow/stages/{}/{hash}.json",
        &hash[..2]
    ));
    remote
        .put(
            &manifest_path,
            bytes::Bytes::from(serde_json::to_vec(&remote_entry).unwrap()),
        )
        .await
        .unwrap();

    let mut cfg = test_cfg(&tmp);
    cfg.working_dir = Some(tmp.path().to_path_buf());
    cfg.remote_store = Some(remote);
    cfg.remote_prefix = Some("org/repo".into());
    let run_id = Uuid::now_v7();
    let journal = open_journal(&tmp, run_id);
    prepare_stage(&journal, run_id, "remoteinvalid");

    let error = run_local(&resolved, &cfg, &journal, run_id, 1)
        .await
        .unwrap_err();
    assert!(matches!(error, CrabError::CacheEntryInvalid { .. }));
    assert!(!tmp.path().join("executed.txt").exists());
    assert!(!tmp.path().join("escape.txt").exists());
}

#[test]
fn rfc3339_millis_produces_expected_shape() {
    let s = now_rfc3339_millis().unwrap();
    // 2026-04-27T14:23:11.083Z is 24 chars; shape must match.
    assert_eq!(s.len(), 24, "{s}");
    assert!(s.ends_with('Z'));
    assert!(s.contains('T'));
}

#[tokio::test(flavor = "multi_thread")]
async fn miss_path_bumps_workflow_stages_executed() {
    let tmp = TempDir::new().unwrap();
    let src = tmp.path().join("src.txt");
    std::fs::write(&src, b"hello").unwrap();
    let dest = tmp.path().join("dest.txt");

    let stage = Stage {
        outs: vec![Out::new(dest.clone(), OutKind::File)],
        ..Stage::new(StageName::parse("copy").unwrap(), copy_cmd(&src, &dest))
    };
    let resolved = make_resolved(stage);
    let (cfg, metrics) = test_cfg_with_metrics(&tmp);
    let run_id = Uuid::now_v7();
    let j = open_journal(&tmp, run_id);
    prepare_stage(&j, run_id, "copy");

    run_local(&resolved, &cfg, &j, run_id, 1).await.unwrap();

    let snap = metrics.snapshot();
    assert_eq!(snap.workflow_stages_executed, 1);
    assert_eq!(snap.workflow_stage_cache_hits_local, 0);
    assert_eq!(snap.workflow_stages_failed, 0);
    assert_eq!(snap.workflow_stage_retry_attempts, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn hit_path_bumps_workflow_stage_cache_hits_local() {
    let tmp = TempDir::new().unwrap();
    let src = tmp.path().join("src.txt");
    std::fs::write(&src, b"y").unwrap();
    let dest = tmp.path().join("dest.txt");

    let (cfg, metrics) = test_cfg_with_metrics(&tmp);

    let first_stage = Stage {
        outs: vec![Out::new(dest.clone(), OutKind::File)],
        ..Stage::new(StageName::parse("hitme").unwrap(), copy_cmd(&src, &dest))
    };
    let resolved_first = make_resolved(first_stage.clone());
    let run_1 = Uuid::now_v7();
    let j1 = open_journal(&tmp, run_1);
    prepare_stage(&j1, run_1, "hitme");
    run_local(&resolved_first, &cfg, &j1, run_1, 1)
        .await
        .unwrap();

    // Second run: force the hash to stay identical so the
    // executor takes the hit branch.
    let mut second = first_stage;
    second.cmd = Cmd::Shell("exit 99".into());
    let mut resolved_second = make_resolved(second);
    resolved_second.cmd = resolved_first.cmd.clone();

    let run_2 = Uuid::now_v7();
    let j2 = open_journal(&tmp, run_2);
    prepare_stage(&j2, run_2, "hitme");
    run_local(&resolved_second, &cfg, &j2, run_2, 1)
        .await
        .unwrap();

    let snap = metrics.snapshot();
    assert_eq!(snap.workflow_stages_executed, 1, "first run is a miss");
    assert_eq!(
        snap.workflow_stage_cache_hits_local, 1,
        "second run must count as a local hit"
    );
    assert_eq!(snap.workflow_stage_cache_hits_remote, 0);
    assert_eq!(snap.workflow_stages_failed, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn failure_path_bumps_workflow_stages_failed() {
    let tmp = TempDir::new().unwrap();
    let stage = Stage::new(
        StageName::parse("fail").unwrap(),
        Cmd::Shell("exit 1".into()),
    );
    let resolved = make_resolved(stage);
    let (cfg, metrics) = test_cfg_with_metrics(&tmp);
    let run_id = Uuid::now_v7();
    let j = open_journal(&tmp, run_id);
    prepare_stage(&j, run_id, "fail");

    let err = run_local(&resolved, &cfg, &j, run_id, 1).await;
    assert!(err.is_err());

    let snap = metrics.snapshot();
    assert_eq!(snap.workflow_stages_failed, 1);
    assert_eq!(snap.workflow_stages_executed, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn retry_attempt_bumps_workflow_stage_retry_attempts() {
    // `attempt > 1` is the signal for "this is a retry": the
    // outer retry loop owns the loop, the executor just reports.
    // We seed a second attempt row directly via SQL because the
    // journal API today only exposes `insert_stage_start` for
    // attempt 1; the retry-loop wiring that creates attempt > 1
    // rows lands in task 1.8.
    use rusqlite::{Connection, params};

    let tmp = TempDir::new().unwrap();
    let stage = Stage::new(
        StageName::parse("retry").unwrap(),
        Cmd::Shell("exit 1".into()),
    );
    let resolved = make_resolved(stage);
    let (cfg, metrics) = test_cfg_with_metrics(&tmp);
    let run_id = Uuid::now_v7();
    let j = open_journal(&tmp, run_id);
    j.insert_stage_start(run_id, "retry").unwrap();

    // Seed an attempt=2 row in state `Resolved` so the executor's
    // first `transition(CacheChecked)` succeeds and the miss-path
    // flow can proceed to produce a genuine `Failed` transition.
    let db_path = cfg
        .workflow_root
        .join("runs")
        .join(run_id.to_string())
        .join("journal.db");
    let conn = Connection::open(&db_path).unwrap();
    conn.execute(
        "INSERT INTO stage_runs(
                run_id, stage_name, attempt, state, updated_at, payload_json
             ) VALUES (?1, ?2, 2, ?3, ?4, '{}')",
        params![
            run_id.to_string(),
            "retry",
            i64::from(StageState::Resolved.sql_tag()),
            0_i64,
        ],
    )
    .unwrap();

    let _ = run_local(&resolved, &cfg, &j, run_id, 2).await;

    let snap = metrics.snapshot();
    assert_eq!(snap.workflow_stage_retry_attempts, 1);
    assert_eq!(snap.workflow_stages_failed, 1);
}

/// Multi-attempt invariant: invoking `run_local` three times
/// against the same `(run_id, stage_name)` with distinct
/// `attempt` values yields three distinct journal rows, one per
/// attempt. This mirrors what the retry layer (task 1.8 /
/// phase-3 loop wiring) will orchestrate end-to-end; we exercise
/// the executor-level invariant here so the row-per-attempt
/// guarantee doesn't regress while the loop remains unwritten.
///
/// All three attempts run the same failing command so we can
/// avoid hash drift across attempts (each attempt re-computes
/// `stage_hash` from its resolved inputs — using distinct
/// commands across attempts would make the third attempt's
/// `CacheChecked` miss semantics tangled with the shared run_id
/// without adding coverage the `happy_path_commits_entry` test
/// already provides). The important invariant is the row-count
/// and per-attempt terminal state.
#[tokio::test(flavor = "multi_thread")]
async fn three_attempts_land_three_stage_run_rows() {
    use rusqlite::{Connection, params};

    let tmp = TempDir::new().unwrap();
    let stage = Stage::new(
        StageName::parse("flaky").unwrap(),
        Cmd::Shell("exit 1".into()),
    );
    let resolved = make_resolved(stage);
    let (cfg, metrics) = test_cfg_with_metrics(&tmp);
    let run_id = Uuid::now_v7();
    let j = open_journal(&tmp, run_id);

    // Attempt 1 — insert_stage_start seeds the row at Resolving,
    // then transition to Resolved so the executor can drive the
    // state machine forward.
    j.insert_stage_start(run_id, "flaky").unwrap();
    j.transition(run_id, "flaky", 1, StageState::Resolved, "{}")
        .unwrap();

    let _ = run_local(&resolved, &cfg, &j, run_id, 1).await;

    // Attempts 2 and 3 need their rows seeded directly — the
    // journal's public API only exposes `insert_stage_start` for
    // attempt 1 (matching the production call site in
    // `cmd/run.rs`; the retry loop that creates attempt > 1 rows
    // lands in phase 3). Mirror the SQL the retry loop will emit.
    let db_path = cfg
        .workflow_root
        .join("runs")
        .join(run_id.to_string())
        .join("journal.db");
    let conn = Connection::open(&db_path).unwrap();
    for attempt in [2_u32, 3_u32] {
        conn.execute(
            "INSERT INTO stage_runs(
                    run_id, stage_name, attempt, state, updated_at, payload_json
                 ) VALUES (?1, ?2, ?3, ?4, ?5, '{}')",
            params![
                run_id.to_string(),
                "flaky",
                i64::from(attempt),
                i64::from(StageState::Resolved.sql_tag()),
                0_i64,
            ],
        )
        .unwrap();

        let _ = run_local(&resolved, &cfg, &j, run_id, attempt).await;
    }

    // Three distinct rows exist for this run.
    let rows: Vec<(i64, i64)> = conn
        .prepare(
            "SELECT attempt, state FROM stage_runs
                 WHERE run_id = ?1 AND stage_name = ?2
                 ORDER BY attempt",
        )
        .unwrap()
        .query_map(params![run_id.to_string(), "flaky"], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();

    assert_eq!(rows.len(), 3, "one row per attempt; got {rows:?}");
    assert_eq!(rows[0].0, 1);
    assert_eq!(rows[1].0, 2);
    assert_eq!(rows[2].0, 3);
    let failed = i64::from(StageState::Failed.sql_tag());
    for (attempt, state) in &rows {
        assert_eq!(
            *state, failed,
            "attempt {attempt} must end in Failed (tag {failed}), got {state}"
        );
    }

    // Metrics: attempts 2 and 3 count as retries (attempt > 1);
    // all three failed so the failure counter reads 3.
    let snap = metrics.snapshot();
    assert_eq!(
        snap.workflow_stage_retry_attempts, 2,
        "retry counter must bump for attempts 2 and 3"
    );
    assert_eq!(
        snap.workflow_stages_failed, 3,
        "every attempt failed so the stage-failure counter must read 3"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn none_metrics_is_a_no_op() {
    // The executor must still work end-to-end when callers
    // decline to wire in a Metrics arc — phase 1 unit tests do
    // this and we don't want to force a metrics dep on them.
    let tmp = TempDir::new().unwrap();
    let src = tmp.path().join("src.txt");
    std::fs::write(&src, b"x").unwrap();
    let dest = tmp.path().join("dest.txt");

    let stage = Stage {
        outs: vec![Out::new(dest.clone(), OutKind::File)],
        ..Stage::new(StageName::parse("nomx").unwrap(), copy_cmd(&src, &dest))
    };
    let resolved = make_resolved(stage);
    let cfg = test_cfg(&tmp); // metrics = None
    let run_id = Uuid::now_v7();
    let j = open_journal(&tmp, run_id);
    prepare_stage(&j, run_id, "nomx");

    let entry = run_local(&resolved, &cfg, &j, run_id, 1)
        .await
        .expect("executor must not require metrics");
    assert_eq!(entry.stage_name, "nomx");
}

// --- Dep resolver tests ---------------------------------------
//
// Each test covers one fallback tier in isolation, then a final
// priority test proves the ordering matches the design spec.

fn make_cache_entry(stage: &str, out_path: &Path, hash: [u8; 32]) -> StageCacheEntry {
    use crate::cache::{CachedCmd, CachedOut, ENTRY_SCHEMA_VERSION};

    StageCacheEntry {
        schema_version: ENTRY_SCHEMA_VERSION,
        stage_hash: StageHash([0u8; 32]),
        stage_name: stage.to_owned(),
        cmd: CachedCmd::Shell {
            shell: "true".into(),
        },
        outs: vec![CachedOut {
            path: out_path.to_path_buf(),
            kind: OutKind::File,
            push: true,
            remote: None,
            file_hash: format!("b3:{}", hex_of(&hash)),
            size: 1,
            mode: 0o644,
            tree_manifest: None,
        }],
        metrics: Vec::new(),
        plots: Vec::new(),
        executed_at: "1970-01-01T00:00:00.000Z".into(),
        duration_ms: 0,
        exec_id: None,
        attempts: 1,
        host_fingerprint: "test".into(),
    }
}

fn hex_of(bytes: &[u8; 32]) -> String {
    let mut s = String::with_capacity(64);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(s, "{b:02x}");
    }
    s
}

#[test]
fn resolver_hits_in_memory_run_state_first() {
    let tmp = TempDir::new().unwrap();
    let out_path = PathBuf::from("artifact.bin");
    let hash = [0xAAu8; 32];

    let mut state = RunState::new();
    let name = StageName::parse("producer").unwrap();
    state.insert(name.clone(), make_cache_entry("producer", &out_path, hash));

    let resolver = StageOutResolver::new(&state, None, tmp.path());
    let resolved = resolver.resolve_stage_out(&name, &out_path).unwrap();
    assert_eq!(resolved, Some(hash));
}

#[test]
fn resolver_falls_back_to_lockfile_when_run_state_empty() {
    use std::collections::BTreeMap;

    let tmp = TempDir::new().unwrap();
    let out_path = PathBuf::from("artifact.bin");
    let hash = [0xBBu8; 32];

    // Build a lockfile by upserting from a synthetic cache entry.
    let entry = make_cache_entry("producer", &out_path, hash);
    let mut lock = Lockfile::new();
    lock.upsert(&entry, Vec::new(), BTreeMap::new(), BTreeMap::new())
        .unwrap();

    let state = RunState::new();
    let name = StageName::parse("producer").unwrap();
    let resolver = StageOutResolver::new(&state, Some(&lock), tmp.path());
    let resolved = resolver.resolve_stage_out(&name, &out_path).unwrap();
    assert_eq!(resolved, Some(hash));
}

#[test]
fn resolver_falls_back_to_working_tree_when_neither_source_matches() {
    let tmp = TempDir::new().unwrap();
    let out_path = PathBuf::from("artifact.bin");
    let bytes = b"on-disk bytes";
    std::fs::write(tmp.path().join(&out_path), bytes).unwrap();
    let expected: [u8; 32] = *blake3::hash(bytes).as_bytes();

    let state = RunState::new();
    let name = StageName::parse("producer").unwrap();
    let resolver = StageOutResolver::new(&state, None, tmp.path());
    let resolved = resolver.resolve_stage_out(&name, &out_path).unwrap();
    assert_eq!(resolved, Some(expected));
}

#[test]
fn resolver_returns_none_when_no_source_has_the_out() {
    let tmp = TempDir::new().unwrap();
    let state = RunState::new();
    let name = StageName::parse("producer").unwrap();
    let resolver = StageOutResolver::new(&state, None, tmp.path());
    let resolved = resolver
        .resolve_stage_out(&name, Path::new("never-produced.bin"))
        .unwrap();
    assert_eq!(
        resolved, None,
        "missing on every tier must be None so the caller can emit StageDepMissing"
    );
}

#[test]
fn resolver_prefers_run_state_over_lockfile_and_working_tree() {
    use std::collections::BTreeMap;

    let tmp = TempDir::new().unwrap();
    let out_path = PathBuf::from("artifact.bin");
    let memory_hash = [0x11u8; 32];
    let lockfile_hash = [0x22u8; 32];

    // Working tree has yet a third set of bytes — the resolver
    // must prefer run state and never even look here.
    std::fs::write(tmp.path().join(&out_path), b"working tree").unwrap();

    let mut lock = Lockfile::new();
    let entry_for_lock = make_cache_entry("producer", &out_path, lockfile_hash);
    lock.upsert(
        &entry_for_lock,
        Vec::new(),
        BTreeMap::new(),
        BTreeMap::new(),
    )
    .unwrap();

    let mut state = RunState::new();
    let name = StageName::parse("producer").unwrap();
    state.insert(
        name.clone(),
        make_cache_entry("producer", &out_path, memory_hash),
    );

    let resolver = StageOutResolver::new(&state, Some(&lock), tmp.path());
    let resolved = resolver.resolve_stage_out(&name, &out_path).unwrap();
    assert_eq!(resolved, Some(memory_hash), "run state must win");
}

#[test]
fn resolver_prefers_lockfile_over_working_tree() {
    use std::collections::BTreeMap;

    let tmp = TempDir::new().unwrap();
    let out_path = PathBuf::from("artifact.bin");
    let lockfile_hash = [0x33u8; 32];

    std::fs::write(tmp.path().join(&out_path), b"different bytes on disk").unwrap();

    let mut lock = Lockfile::new();
    let entry_for_lock = make_cache_entry("producer", &out_path, lockfile_hash);
    lock.upsert(
        &entry_for_lock,
        Vec::new(),
        BTreeMap::new(),
        BTreeMap::new(),
    )
    .unwrap();

    let state = RunState::new();
    let name = StageName::parse("producer").unwrap();
    let resolver = StageOutResolver::new(&state, Some(&lock), tmp.path());
    let resolved = resolver.resolve_stage_out(&name, &out_path).unwrap();
    assert_eq!(
        resolved,
        Some(lockfile_hash),
        "lockfile must win over working-tree fallback"
    );
}

// --- resolve_dep_hashes multi-stage integration ---------------

#[test]
fn resolve_dep_hashes_mixes_path_and_stage_out() {
    let tmp = TempDir::new().unwrap();

    // A Path dep that exists on disk.
    let input_rel = PathBuf::from("input.csv");
    std::fs::write(tmp.path().join(&input_rel), b"csv bytes").unwrap();
    let input_expected: [u8; 32] = *blake3::hash(b"csv bytes").as_bytes();

    // A StageOut dep resolved from in-memory run state.
    let out_rel = PathBuf::from("model.pkl");
    let stage_out_hash = [0x77u8; 32];
    let producer = StageName::parse("train").unwrap();
    let mut state = RunState::new();
    state.insert(
        producer.clone(),
        make_cache_entry("train", &out_rel, stage_out_hash),
    );

    let consumer = StageName::parse("evaluate").unwrap();
    let deps = vec![
        Dep::Path(input_rel.clone()),
        Dep::StageOut {
            stage: producer.clone(),
            out: out_rel.clone(),
        },
    ];

    let resolver = StageOutResolver::new(&state, None, tmp.path());
    let hashes = resolve_dep_hashes(&consumer, &deps, tmp.path(), &resolver).unwrap();

    assert_eq!(hashes.len(), 2);
    // Path dep keyed by the plain relative path.
    assert_eq!(hashes.get("input.csv"), Some(&input_expected));
    // Stage-out keyed as `<producer>:<out>` so stage-outs can't
    // collide with a same-named path dep.
    assert_eq!(hashes.get("train:model.pkl"), Some(&stage_out_hash));
}

#[test]
fn resolve_dep_hashes_stage_out_miss_raises_stage_dep_missing() {
    let tmp = TempDir::new().unwrap();
    let state = RunState::new();
    let resolver = StageOutResolver::new(&state, None, tmp.path());
    let consumer = StageName::parse("evaluate").unwrap();
    let deps = vec![Dep::StageOut {
        stage: StageName::parse("never-ran").unwrap(),
        out: PathBuf::from("ghost.bin"),
    }];

    let err = resolve_dep_hashes(&consumer, &deps, tmp.path(), &resolver)
        .expect_err("missing stage-out on every tier must fail");
    match err {
        CrabError::StageDepMissing { stage, path } => {
            assert_eq!(stage, "evaluate");
            assert_eq!(path, PathBuf::from("ghost.bin"));
        }
        other => panic!("wrong variant: {other}"),
    }
}

#[test]
fn resolve_dep_hashes_accepts_pinned_url_digest() {
    let tmp = TempDir::new().unwrap();
    let state = RunState::new();
    let resolver = StageOutResolver::new(&state, None, tmp.path());
    let consumer = StageName::parse("evaluate").unwrap();
    let deps = vec![Dep::Url {
        url: "https://example.com/file".into(),
        digest: Some(format!("b3:{}", "12".repeat(32))),
    }];

    let hashes = resolve_dep_hashes(&consumer, &deps, tmp.path(), &resolver)
        .expect("pinned URL deps should resolve from digest");
    assert_eq!(hashes.get("https://example.com/file"), Some(&[0x12; 32]));
}

#[test]
fn resolve_dep_hashes_accepts_unpinned_http_url_dep() {
    let tmp = TempDir::new().unwrap();
    let state = RunState::new();
    let resolver = StageOutResolver::new(&state, None, tmp.path());
    let consumer = StageName::parse("evaluate").unwrap();
    let url = crate::stage::test_support::serve_http_body_n(b"executor-url-body", 2);
    let deps = vec![Dep::Url {
        url: url.clone(),
        digest: None,
    }];

    let hashes = resolve_dep_hashes(&consumer, &deps, tmp.path(), &resolver)
        .expect("HTTP URL deps should resolve from fetched bytes");
    assert_eq!(
        hashes.get(&url),
        Some(blake3::hash(b"executor-url-body").as_bytes())
    );
}

#[test]
fn resolve_dep_hashes_refuses_unpinned_unsupported_url_deps() {
    let tmp = TempDir::new().unwrap();
    let state = RunState::new();
    let resolver = StageOutResolver::new(&state, None, tmp.path());
    let consumer = StageName::parse("evaluate").unwrap();
    let deps = vec![Dep::Url {
        url: "ssh://example.com/file".into(),
        digest: None,
    }];

    let err = resolve_dep_hashes(&consumer, &deps, tmp.path(), &resolver)
        .expect_err("unsupported URL deps need provider fetch support");
    assert!(matches!(err, CrabError::StageRemoteExecutionUnsupported));
}

#[tokio::test(flavor = "multi_thread")]
async fn directory_out_is_hashed_via_tree_manifest() {
    // Stage declares a directory out; the command populates it
    // with two files. The executor must hash the tree, not fail
    // on the kind, and produce a `b3:` prefixed hash matching
    // `hasher::hash_directory`.
    let tmp = TempDir::new().unwrap();
    let dest = tmp.path().join("outdir");

    let stage = Stage {
        outs: vec![Out::new(dest.clone(), OutKind::Directory)],
        ..Stage::new(
            StageName::parse("mkdir").unwrap(),
            Cmd::Shell(format!(
                "mkdir -p {d} && echo a > {d}/a.txt && echo b > {d}/b.txt",
                d = dest.to_string_lossy(),
            )),
        )
    };
    let resolved = make_resolved(stage);
    let cfg = test_cfg(&tmp);
    let run_id = Uuid::now_v7();
    let j = open_journal(&tmp, run_id);
    prepare_stage(&j, run_id, "mkdir");

    let entry = run_local(&resolved, &cfg, &j, run_id, 1)
        .await
        .expect("directory out should hash successfully");
    assert_eq!(entry.outs.len(), 1);
    assert_eq!(entry.outs[0].kind, OutKind::Directory);
    assert!(entry.outs[0].file_hash.starts_with("b3:"));

    // Recomputing the tree hash directly should match what the
    // executor recorded on the cache entry.
    let direct = crate::hasher::hash_directory(&dest, true).unwrap();
    let expected = format!("b3:{}", hex_of(&direct.hash));
    assert_eq!(entry.outs[0].file_hash, expected);
}

#[tokio::test(flavor = "multi_thread")]
async fn uncached_absolute_out_is_hashed_as_external_local_output() {
    let tmp = TempDir::new().unwrap();
    let dest = tmp.path().join("external.txt");
    let mut external = Out::new(dest.clone(), OutKind::File);
    external.cache = false;
    external.push = false;

    let stage = Stage {
        outs: vec![external],
        ..Stage::new(
            StageName::parse("external").unwrap(),
            Cmd::Shell(format!("printf external > {}", dest.to_string_lossy())),
        )
    };
    let resolved = make_resolved(stage);
    let cfg = test_cfg(&tmp);
    let run_id = Uuid::now_v7();
    let j = open_journal(&tmp, run_id);
    prepare_stage(&j, run_id, "external");

    let entry = run_local(&resolved, &cfg, &j, run_id, 1)
        .await
        .expect("absolute uncached out should hash successfully");
    assert_eq!(entry.outs.len(), 1);
    assert_eq!(entry.outs[0].path, dest);
    assert_eq!(
        entry.outs[0].file_hash,
        format!("b3:{}", blake3::hash(b"external").to_hex())
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn uncached_http_url_out_is_hashed_as_external_output() {
    let tmp = TempDir::new().unwrap();
    let url = crate::stage::test_support::serve_http_body_once(b"external-url");
    let mut external = Out::new(PathBuf::from(&url), OutKind::File);
    external.cache = false;
    external.push = false;

    let stage = Stage {
        outs: vec![external],
        ..Stage::new(
            StageName::parse("external_url").unwrap(),
            Cmd::Shell("true".into()),
        )
    };
    let resolved = make_resolved(stage);
    let cfg = test_cfg(&tmp);
    let run_id = Uuid::now_v7();
    let j = open_journal(&tmp, run_id);
    prepare_stage(&j, run_id, "external_url");

    let entry = run_local(&resolved, &cfg, &j, run_id, 1)
        .await
        .expect("HTTP URL output should hash successfully");

    assert_eq!(entry.outs.len(), 1);
    assert_eq!(entry.outs[0].path, PathBuf::from(&url));
    assert!(!entry.outs[0].push);
    assert_eq!(
        entry.outs[0].file_hash,
        format!("b3:{}", blake3::hash(b"external-url").to_hex())
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn uncached_remote_alias_url_out_is_hashed_as_external_output() {
    let tmp = TempDir::new().unwrap();
    let base_url = crate::stage::test_support::serve_http_body_once(b"alias-external-url");
    let base_url = base_url.trim_end_matches("data.bin").to_owned();
    let mut external = Out::new(PathBuf::from("remote://exports/model.bin"), OutKind::File);
    external.cache = false;
    external.push = false;

    let stage = Stage {
        outs: vec![external],
        ..Stage::new(
            StageName::parse("external_alias_url").unwrap(),
            Cmd::Shell("true".into()),
        )
    };
    let resolved = make_resolved(stage);
    let mut cfg = test_cfg(&tmp);
    cfg.remote_aliases = BTreeMap::from([("exports".to_owned(), base_url)]);
    let run_id = Uuid::now_v7();
    let j = open_journal(&tmp, run_id);
    prepare_stage(&j, run_id, "external_alias_url");

    let entry = run_local(&resolved, &cfg, &j, run_id, 1)
        .await
        .expect("remote alias URL output should hash successfully");

    assert_eq!(entry.outs.len(), 1);
    assert_eq!(
        entry.outs[0].path,
        PathBuf::from("remote://exports/model.bin")
    );
    assert_eq!(
        entry.outs[0].file_hash,
        format!("b3:{}", blake3::hash(b"alias-external-url").to_hex())
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn uncached_remote_alias_local_out_is_hashed_as_external_output() {
    let tmp = TempDir::new().unwrap();
    let external_root = tempfile::TempDir::new().unwrap();
    let dest = external_root.path().join("model.bin");
    let mut external = Out::new(PathBuf::from("remote://exports/model.bin"), OutKind::File);
    external.cache = false;
    external.push = false;

    let stage = Stage {
        outs: vec![external],
        ..Stage::new(
            StageName::parse("external_alias_local").unwrap(),
            Cmd::Shell(format!("printf alias-local > {}", dest.to_string_lossy())),
        )
    };
    let resolved = make_resolved(stage);
    let mut cfg = test_cfg(&tmp);
    cfg.remote_aliases = BTreeMap::from([(
        "exports".to_owned(),
        external_root.path().to_string_lossy().into_owned(),
    )]);
    let run_id = Uuid::now_v7();
    let j = open_journal(&tmp, run_id);
    prepare_stage(&j, run_id, "external_alias_local");

    let entry = run_local(&resolved, &cfg, &j, run_id, 1)
        .await
        .expect("remote alias local output should hash successfully");

    assert_eq!(entry.outs.len(), 1);
    assert_eq!(
        entry.outs[0].file_hash,
        format!("b3:{}", blake3::hash(b"alias-local").to_hex())
    );
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn directory_out_with_symlink_is_rejected() {
    use std::os::unix::fs::symlink;

    let tmp = TempDir::new().unwrap();
    let dest = tmp.path().join("outdir");
    std::fs::create_dir_all(&dest).unwrap();
    let target = tmp.path().join("outside.txt");
    std::fs::write(&target, b"t").unwrap();

    // `persist: true` so the pre-exec cleanup leaves the symlink
    // alone; the hasher must reject it at verify time.
    symlink(&target, dest.join("link")).unwrap();

    let stage = Stage {
        persist: true,
        outs: vec![Out::new(dest.clone(), OutKind::Directory)],
        ..Stage::new(
            StageName::parse("symdir").unwrap(),
            Cmd::Shell("true".into()),
        )
    };
    let resolved = make_resolved(stage);
    let cfg = test_cfg(&tmp);
    let run_id = Uuid::now_v7();
    let j = open_journal(&tmp, run_id);
    prepare_stage(&j, run_id, "symdir");

    let err = run_local(&resolved, &cfg, &j, run_id, 1)
        .await
        .expect_err("symlink inside directory out must fail");
    assert!(
        matches!(err, CrabError::StageOutMalformed { reason, .. } if reason.contains("symlink")),
        "wrong variant: {err}"
    );
}

#[test]
fn resolve_dep_hashes_handles_directory_dep() {
    // Directory dep should hash via the tree manifest; the
    // resulting digest must match `hash_directory` run directly
    // against the same directory.
    let tmp = TempDir::new().unwrap();
    let dep_dir = tmp.path().join("inputs");
    std::fs::create_dir_all(&dep_dir).unwrap();
    std::fs::write(dep_dir.join("a.txt"), b"hello").unwrap();
    std::fs::write(dep_dir.join("b.txt"), b"world").unwrap();

    let state = RunState::new();
    let resolver = StageOutResolver::new(&state, None, tmp.path());
    let consumer = StageName::parse("reader").unwrap();
    let deps = vec![Dep::Path(dep_dir.clone())];

    let hashes = resolve_dep_hashes(&consumer, &deps, tmp.path(), &resolver)
        .expect("directory dep should resolve");
    assert_eq!(hashes.len(), 1);

    let direct = crate::hasher::hash_directory(&dep_dir, true).unwrap();
    let (_, got) = hashes.into_iter().next().unwrap();
    assert_eq!(got, direct.hash);
}

#[test]
fn resolve_dep_hashes_with_wdir_resolves_relative_to_wdir() {
    // When wdir is set, relative dep paths should be resolved
    // against repo_root/wdir/ and stored with the wdir/ prefix.
    let tmp = TempDir::new().unwrap();
    let wdir = Path::new("training");
    let training_dir = tmp.path().join("training");
    std::fs::create_dir_all(&training_dir).unwrap();
    std::fs::write(training_dir.join("data.csv"), b"col1,col2\n1,2\n").unwrap();

    let state = RunState::new();
    let resolver = StageOutResolver::new(&state, None, tmp.path());
    let consumer = StageName::parse("train").unwrap();
    let deps = vec![Dep::Path(PathBuf::from("data.csv"))];

    let hashes = resolve_dep_hashes_with_wdir(&consumer, &deps, tmp.path(), &resolver, Some(wdir))
        .expect("wdir-relative dep should resolve");
    assert_eq!(hashes.len(), 1);

    // The key should be repo-relative: "training/data.csv"
    let key = hashes.keys().next().unwrap();
    assert_eq!(key, "training/data.csv");

    // The hash should match hashing the actual file
    let actual_hash = {
        let mut hasher = blake3::Hasher::new();
        let mut file = std::fs::File::open(training_dir.join("data.csv")).unwrap();
        std::io::copy(&mut file, &mut hasher).unwrap();
        *hasher.finalize().as_bytes()
    };
    assert_eq!(hashes["training/data.csv"], actual_hash);
}

#[test]
fn resolve_dep_hashes_with_wdir_none_behaves_like_original() {
    // When wdir is None, behavior should be identical to the
    // original resolve_dep_hashes.
    let tmp = TempDir::new().unwrap();
    std::fs::write(tmp.path().join("input.txt"), b"hello").unwrap();

    let state = RunState::new();
    let resolver = StageOutResolver::new(&state, None, tmp.path());
    let consumer = StageName::parse("stage").unwrap();
    let deps = vec![Dep::Path(PathBuf::from("input.txt"))];

    let hashes_original = resolve_dep_hashes(&consumer, &deps, tmp.path(), &resolver)
        .expect("original should resolve");
    let hashes_wdir = resolve_dep_hashes_with_wdir(&consumer, &deps, tmp.path(), &resolver, None)
        .expect("wdir=None should resolve");

    assert_eq!(hashes_original, hashes_wdir);
}

#[test]
fn resolve_dep_hashes_with_wdir_absolute_path_unchanged() {
    // Absolute dep paths should not be affected by wdir.
    let tmp = TempDir::new().unwrap();
    let abs_file = tmp.path().join("absolute.txt");
    std::fs::write(&abs_file, b"absolute content").unwrap();

    let state = RunState::new();
    let resolver = StageOutResolver::new(&state, None, tmp.path());
    let consumer = StageName::parse("stage").unwrap();
    let deps = vec![Dep::Path(abs_file.clone())];

    let hashes = resolve_dep_hashes_with_wdir(
        &consumer,
        &deps,
        tmp.path(),
        &resolver,
        Some(Path::new("subdir")),
    )
    .expect("absolute path should resolve regardless of wdir");

    // Key should be the absolute path, not prefixed with wdir
    let key = hashes.keys().next().unwrap();
    assert_eq!(key, &abs_file.to_string_lossy().into_owned());
}
