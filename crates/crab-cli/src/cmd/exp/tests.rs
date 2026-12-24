use super::*;

#[test]
fn parse_overrides_accepts_valid_entries() {
    let out = parse_overrides(&["a=1".into(), "b.c=hello world".into(), "empty=".into()]).unwrap();
    assert_eq!(out.get("a").unwrap(), "1");
    assert_eq!(out.get("b.c").unwrap(), "hello world");
    assert_eq!(out.get("empty").unwrap(), "");
}

#[test]
fn non_queued_exp_run_rejects_sweep_overrides() {
    for entry in [
        "model.arch=choice(resnet,efficientnet)",
        "model.lr=range(1,4)",
        "model.arch=resnet,efficientnet",
    ] {
        let err = reject_sweeps_without_queue(&[entry.to_owned()]).unwrap_err();
        assert!(matches!(err, CrabError::Configuration { .. }));
    }
}

#[test]
fn non_queued_exp_run_accepts_scalar_values_with_commas_when_quoted_or_nested() {
    reject_sweeps_without_queue(&[
        "model.label='resnet,efficientnet'".to_owned(),
        "model.layers=[1, 2]".to_owned(),
    ])
    .unwrap();
}

#[test]
fn run_args_accept_dvc_set_param_alias() {
    let args = RunArgs::try_parse_from(["run", "--set-param", "model.lr=0.01"]).unwrap();
    assert_eq!(args.set, vec!["model.lr=0.01"]);

    let args = RunArgs::try_parse_from([
        "run",
        "-S",
        "model.lr=0.02",
        "--queue",
        "-n",
        "sweep",
        "-m",
        "try lower lr",
        "--temp",
        "-C",
        "secrets.env",
    ])
    .unwrap();
    assert_eq!(args.set, vec!["model.lr=0.02"]);
    assert!(args.queue);
    assert_eq!(args.name.as_deref(), Some("sweep"));
    assert_eq!(args.message.as_deref(), Some("try lower lr"));
    assert!(args.temp);
    assert_eq!(args.copy_paths, vec![PathBuf::from("secrets.env")]);

    let args = RunArgs::try_parse_from([
        "run",
        "--run-all",
        "-j",
        "2",
        "-f",
        "--pull",
        "--allow-missing",
        "-k",
        "--ignore-errors",
    ])
    .unwrap();
    assert!(args.run_all);
    assert_eq!(args.jobs, Some(2));
    assert!(args.force);
    assert!(args.pull);
    assert!(args.allow_missing);
    assert!(args.keep_going);
    assert!(args.ignore_errors);

    let args = RunArgs::try_parse_from(["run", "--dry", "train"]).unwrap();
    assert!(args.dry_run);
    assert_eq!(args.targets, vec!["train".to_owned()]);

    let args = RunArgs::try_parse_from(["run", "train", "--json"]).unwrap();
    assert!(args.json);
    assert_eq!(args.targets, vec!["train".to_owned()]);

    let args = RunArgs::try_parse_from(["run", "--dry-run"]).unwrap();
    assert!(args.dry_run);

    let err = RunArgs::try_parse_from(["run", "--queue", "--dry"]).unwrap_err();
    assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);

    let args = RunArgs::try_parse_from(["run", "--single-item", "--glob", "train_*"]).unwrap();
    assert!(args.single_item);
    assert!(args.glob);
    assert_eq!(args.targets, vec!["train_*".to_owned()]);

    let args = RunArgs::try_parse_from(["run", "--pipeline", "evaluate"]).unwrap();
    assert!(args.pipeline);
    assert_eq!(args.targets, vec!["evaluate".to_owned()]);

    let args = RunArgs::try_parse_from(["run", "-R", "pipelines.train"]).unwrap();
    assert!(args.recursive);
    assert_eq!(args.targets, vec!["pipelines.train".to_owned()]);

    let args = RunArgs::try_parse_from(["run", "--force-downstream", "train"]).unwrap();
    assert!(args.force_downstream);
    assert_eq!(args.targets, vec!["train".to_owned()]);

    let args = RunArgs::try_parse_from(["run", "-i", "train"]).unwrap();
    assert!(args.interactive);
    assert_eq!(args.targets, vec!["train".to_owned()]);

    let err = RunArgs::try_parse_from(["run", "--queue", "--run-all"]).unwrap_err();
    assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);

    let err =
        RunArgs::try_parse_from(["run", "--single-item", "--downstream", "train"]).unwrap_err();
    assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);
}

#[test]
fn checkpoint_selector_rejects_sequence_ambiguity_across_stages() {
    let temp = tempfile::tempdir().unwrap();
    let first = temp.path().join("train.json");
    let second = temp.path().join("evaluate.json");
    let record = |stage: &str| CheckpointRecord {
        schema_version: CHECKPOINT_SCHEMA_VERSION,
        id: format!("{stage}-checkpoint"),
        experiment: "exp".to_owned(),
        stage: stage.to_owned(),
        sequence: 0,
        parent: None,
        request_nonce: None,
        stage_hash: format!("b3:{}", "cd".repeat(32)),
        created_at_unix_ms: 0,
        outputs: BTreeMap::new(),
        metrics: BTreeMap::new(),
        terminal: false,
        resumable: true,
    };
    CheckpointLineage {
        schema_version: CHECKPOINT_SCHEMA_VERSION,
        records: vec![record("train")],
    }
    .save_atomic(&first)
    .unwrap();
    CheckpointLineage {
        schema_version: CHECKPOINT_SCHEMA_VERSION,
        records: vec![record("evaluate")],
    }
    .save_atomic(&second)
    .unwrap();
    assert!(select_checkpoint_from_paths(&[first, second], "0").is_err());
}

#[test]
fn checkpoint_apply_rejects_corrupt_immutable_payload() {
    let temp = tempfile::tempdir().unwrap();
    let state_root = temp.path().join("state");
    let target_root = temp.path().join("target");
    let bytes = b"checkpoint-bytes";
    let digest = blake3::hash(bytes).to_hex().to_string();
    let object = state_root.join("objects").join(&digest).join("payload");
    fs::create_dir_all(object.parent().unwrap()).unwrap();
    fs::write(&object, bytes).unwrap();
    let record = CheckpointRecord {
        schema_version: CHECKPOINT_SCHEMA_VERSION,
        id: "checkpoint".to_owned(),
        experiment: "exp".to_owned(),
        stage: "train".to_owned(),
        sequence: 0,
        parent: None,
        request_nonce: None,
        stage_hash: format!("b3:{}", "cd".repeat(32)),
        created_at_unix_ms: 0,
        outputs: BTreeMap::from([("model.bin".to_owned(), format!("b3:{digest}"))]),
        metrics: BTreeMap::new(),
        terminal: false,
        resumable: true,
    };
    let applied = apply_checkpoint_record_to(&state_root, &target_root, &record).unwrap();
    assert_eq!(applied, vec![PathBuf::from("model.bin")]);
    assert_eq!(fs::read(target_root.join("model.bin")).unwrap(), bytes);
    fs::write(&object, b"corrupt").unwrap();
    assert!(apply_checkpoint_record_to(&state_root, &target_root, &record).is_err());
}

#[test]
fn resume_checkpoint_state_copy_is_validated_and_drops_transient_locks() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source");
    let destination = temp.path().join("destination");
    let bytes = b"checkpoint-bytes";
    let digest = blake3::hash(bytes).to_hex().to_string();
    let object = source.join("objects").join(&digest).join("payload");
    fs::create_dir_all(object.parent().unwrap()).unwrap();
    fs::write(&object, bytes).unwrap();
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("train.lock"), b"stale lock").unwrap();
    let record = CheckpointRecord {
        schema_version: CHECKPOINT_SCHEMA_VERSION,
        id: "checkpoint".to_owned(),
        experiment: "source-exp".to_owned(),
        stage: "train".to_owned(),
        sequence: 0,
        parent: None,
        request_nonce: None,
        stage_hash: format!("b3:{}", "cd".repeat(32)),
        created_at_unix_ms: 0,
        outputs: BTreeMap::from([("model.bin".to_owned(), format!("b3:{digest}"))]),
        metrics: BTreeMap::new(),
        terminal: false,
        resumable: true,
    };
    CheckpointLineage {
        schema_version: CHECKPOINT_SCHEMA_VERSION,
        records: vec![record.clone()],
    }
    .save_atomic(&source.join("train.json"))
    .unwrap();

    copy_checkpoint_state(&source, &destination, temp.path()).unwrap();
    assert!(!destination.join("train.lock").exists());
    let copied = CheckpointLineage::load(&destination.join("train.json")).unwrap();
    assert_eq!(copied.records, vec![record]);
    assert_eq!(
        fs::read(destination.join("objects").join(digest).join("payload")).unwrap(),
        bytes
    );
}

#[test]
fn save_args_accept_dvc_message_and_include_untracked() {
    let args = SaveArgs::try_parse_from([
        "save",
        "-R",
        "-f",
        "models/dvc.yaml",
        "-n",
        "manual",
        "-m",
        "record baseline",
        "-I",
        "notes.txt",
    ])
    .unwrap();

    assert!(args.recursive);
    assert!(args.force);
    assert_eq!(args.name.as_deref(), Some("manual"));
    assert_eq!(args.message.as_deref(), Some("record baseline"));
    assert_eq!(args.include_untracked, vec![PathBuf::from("notes.txt")]);
    assert_eq!(args.targets, vec!["models/dvc.yaml".to_owned()]);
}

#[test]
fn clean_args_accept_json() {
    let args = CleanArgs::try_parse_from(["clean", "--json"]).unwrap();
    assert!(args.json);
}

#[test]
fn exp_clean_removes_stale_runtime_files_and_keeps_active_queue_tmpdir() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let active = ExperimentId::new_v7();
    let done = ExperimentId::new_v7();
    let orphan = ExperimentId::new_v7();
    let missing = ExperimentId::new_v7();
    let exp_parent = root.join(".crab/workflow/exp");
    let queue_parent = root.join(".crab/exp-queue");
    let running_dir = queue_parent.join("running");
    let kill_dir = queue_parent.join("kill");
    let logs_dir = queue_parent.join("logs");
    let active_tmpdir = exp_parent.join(active.to_string());
    let done_tmpdir = exp_parent.join(done.to_string());
    let orphan_tmpdir = exp_parent.join(orphan.to_string());

    std::fs::create_dir_all(&active_tmpdir).unwrap();
    std::fs::create_dir_all(&done_tmpdir).unwrap();
    std::fs::create_dir_all(&orphan_tmpdir).unwrap();
    std::fs::create_dir_all(&running_dir).unwrap();
    std::fs::create_dir_all(&kill_dir).unwrap();
    std::fs::create_dir_all(&logs_dir).unwrap();

    let queue = ExpQueue::new(queue_parent.clone());
    queue
        .enqueue(&ExpQueueEntry {
            id: active.to_string(),
            queued_at: "2026-06-17T00:00:00.000Z".to_owned(),
            base_commit: "abc123".to_owned(),
            name: None,
            message: None,
            param_overrides: BTreeMap::new(),
            targets: Vec::new(),
            recursive: false,
            single_item: false,
            downstream: false,
            force_downstream: false,
            pipeline: false,
            all_pipelines: false,
            glob: false,
            copy_paths: Vec::new(),
            status: ExpStatus::Running,
        })
        .unwrap();
    queue
        .enqueue(&ExpQueueEntry {
            id: done.to_string(),
            queued_at: "2026-06-17T00:00:01.000Z".to_owned(),
            base_commit: "abc123".to_owned(),
            name: None,
            message: None,
            param_overrides: BTreeMap::new(),
            targets: Vec::new(),
            recursive: false,
            single_item: false,
            downstream: false,
            force_downstream: false,
            pipeline: false,
            all_pipelines: false,
            glob: false,
            copy_paths: Vec::new(),
            status: ExpStatus::Done,
        })
        .unwrap();

    let active_marker = running_dir.join(format!("{active}.json"));
    let done_marker = running_dir.join(format!("{done}.json"));
    std::fs::write(
        &active_marker,
        serde_json::to_vec_pretty(&serde_json::json!({
            "id": active.to_string(),
            "tmpdir": active_tmpdir,
            "started_at": "2026-06-17T00:00:02.000Z"
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        &done_marker,
        serde_json::to_vec_pretty(&serde_json::json!({
            "id": done.to_string(),
            "tmpdir": done_tmpdir,
            "started_at": "2026-06-17T00:00:03.000Z"
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(kill_dir.join(format!("{active}.json")), "force\n").unwrap();
    std::fs::write(kill_dir.join(format!("{done}.json")), "force\n").unwrap();
    std::fs::write(logs_dir.join(format!("{done}.log")), "done\n").unwrap();
    std::fs::write(logs_dir.join(format!("{missing}.log")), "missing\n").unwrap();

    let payload = run_exp_clean(&CleanArgs { json: true }, root).unwrap();

    assert_eq!(payload.removed_tmpdirs, 2);
    assert_eq!(payload.removed_active_markers, 1);
    assert_eq!(payload.removed_kill_requests, 1);
    assert_eq!(payload.removed_logs, 1);
    assert!(active_tmpdir.exists());
    assert!(!done_tmpdir.exists());
    assert!(!orphan_tmpdir.exists());
    assert!(active_marker.exists());
    assert!(!done_marker.exists());
    assert!(kill_dir.join(format!("{active}.json")).exists());
    assert!(!kill_dir.join(format!("{done}.json")).exists());
    assert!(logs_dir.join(format!("{done}.log")).exists());
    assert!(!logs_dir.join(format!("{missing}.log")).exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn exp_run_dry_run_does_not_persist_metadata() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    init_dry_run_workflow_repo(root);

    let args = RunArgs::try_parse_from(["run", "--dry"]).unwrap();
    run_exp_run(&args, root)
        .await
        .expect("experiment dry run succeeds");

    let summaries = collect_summaries(root).expect("metadata scan succeeds");
    assert!(
        summaries.is_empty(),
        "dry-run experiment must not persist metadata"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn exp_run_copy_paths_overlays_untracked_file() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    init_copy_paths_workflow_repo(root);

    let args = RunArgs::try_parse_from([
        "run",
        "--copy-paths",
        "secret.txt",
        "--message",
        "copied secret into temp run",
    ])
    .unwrap();
    run_exp_run(&args, root)
        .await
        .expect("experiment can read copied untracked file");

    let summaries = collect_summaries(root).expect("metadata scan succeeds");
    assert_eq!(summaries.len(), 1);
    assert_eq!(
        summaries[0].message.as_deref(),
        Some("copied secret into temp run")
    );
    assert_eq!(summaries[0].stages, 1);
}

#[test]
fn exp_save_path_target_filters_stage_metadata() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    init_exp_save_target_repo(root);
    write_test_lockfile(root, &[("root", 1), ("models.train", 2), ("eval.score", 3)]);

    let payload = run_exp_save(
        &SaveArgs {
            name: Some("targeted".to_owned()),
            message: Some("models only".to_owned()),
            force: true,
            recursive: false,
            include_untracked: Vec::new(),
            json: true,
            targets: vec!["models/dvc.yaml".to_owned()],
        },
        root,
    )
    .expect("targeted save succeeds");

    assert_eq!(payload.stages.len(), 1);
    let expected_hash = "02".repeat(32);
    assert_eq!(
        payload.stages.get("models.train").map(String::as_str),
        Some(expected_hash.as_str())
    );
    assert_eq!(
        payload.metrics_files,
        vec![PathBuf::from("models/metrics.json")]
    );

    let exp_id: ExperimentId = payload.exp_id.parse().unwrap();
    let metadata = read_local_metadata(root, &exp_id).unwrap();
    assert_eq!(metadata.stages, payload.stages);
    assert_eq!(
        metadata.metrics.keys().cloned().collect::<Vec<_>>(),
        vec!["models/metrics.json".to_owned()]
    );
}

fn init_dry_run_workflow_repo(root: &Path) {
    run_git(root, &["init", "--initial-branch=main"], "git init").unwrap();
    run_git(
        root,
        &["config", "user.email", "test@example.com"],
        "git config email",
    )
    .unwrap();
    run_git(root, &["config", "user.name", "Test"], "git config name").unwrap();
    run_git(
        root,
        &["config", "commit.gpgsign", "false"],
        "git config signing",
    )
    .unwrap();

    std::fs::create_dir_all(root.join(".crab")).unwrap();
    std::fs::write(
        root.join(".crab/local.toml"),
        "[workflow]\nenabled = true\n",
    )
    .unwrap();
    std::fs::write(root.join(".gitignore"), ".crab/\n").unwrap();
    std::fs::write(
        root.join("crab.yaml"),
        "stages:\n  write:\n    cmd: \"printf 'nope\\n' > out.txt\"\n    outs:\n      - out.txt\n",
    )
    .unwrap();
    run_git(
        root,
        &["add", ".gitignore", "crab.yaml"],
        "git add workflow",
    )
    .unwrap();
    run_git(root, &["commit", "-m", "initial"], "git commit workflow").unwrap();
}

fn init_copy_paths_workflow_repo(root: &Path) {
    run_git(root, &["init", "--initial-branch=main"], "git init").unwrap();
    run_git(
        root,
        &["config", "user.email", "test@example.com"],
        "git config email",
    )
    .unwrap();
    run_git(root, &["config", "user.name", "Test"], "git config name").unwrap();
    run_git(
        root,
        &["config", "commit.gpgsign", "false"],
        "git config signing",
    )
    .unwrap();

    std::fs::create_dir_all(root.join(".crab")).unwrap();
    std::fs::write(
        root.join(".crab/local.toml"),
        "[workflow]\nenabled = true\n",
    )
    .unwrap();
    std::fs::write(
        root.join("crab.yaml"),
        "stages:\n  use_secret:\n    cmd: \"cp secret.txt out.txt\"\n    deps:\n      - secret.txt\n    outs:\n      - out.txt\n",
    )
    .unwrap();
    run_git(
        root,
        &["add", ".crab/local.toml", "crab.yaml"],
        "git add workflow",
    )
    .unwrap();
    run_git(root, &["commit", "-m", "initial"], "git commit workflow").unwrap();
    std::fs::write(root.join("secret.txt"), "copied\n").unwrap();
}

fn init_exp_save_target_repo(root: &Path) {
    run_git(root, &["init", "--initial-branch=main"], "git init").unwrap();
    run_git(
        root,
        &["config", "user.email", "test@example.com"],
        "git config email",
    )
    .unwrap();
    run_git(root, &["config", "user.name", "Test"], "git config name").unwrap();
    run_git(
        root,
        &["config", "commit.gpgsign", "false"],
        "git config signing",
    )
    .unwrap();

    std::fs::create_dir_all(root.join(".crab")).unwrap();
    std::fs::create_dir_all(root.join("models")).unwrap();
    std::fs::create_dir_all(root.join("eval")).unwrap();
    std::fs::write(
        root.join(".crab/local.toml"),
        "[workflow]\nenabled = true\n",
    )
    .unwrap();
    std::fs::write(
        root.join("crab.yaml"),
        "metrics:\n  - root_metrics.json\nstages:\n  root:\n    cmd: \"printf root > root.txt\"\n    outs:\n      - root.txt\n",
    )
    .unwrap();
    std::fs::write(
        root.join("models/crab.yaml"),
        "metrics:\n  - metrics.json\nstages:\n  train:\n    cmd: \"printf model > model.txt\"\n    outs:\n      - model.txt\n",
    )
    .unwrap();
    std::fs::write(
        root.join("eval/crab.yaml"),
        "metrics:\n  - metrics.json\nstages:\n  score:\n    cmd: \"printf eval > score.txt\"\n    outs:\n      - score.txt\n",
    )
    .unwrap();
    std::fs::write(root.join("root_metrics.json"), "{\"accuracy\":0.1}\n").unwrap();
    std::fs::write(root.join("models/metrics.json"), "{\"accuracy\":0.9}\n").unwrap();
    std::fs::write(root.join("eval/metrics.json"), "{\"accuracy\":0.2}\n").unwrap();
    run_git(root, &["add", "-A"], "git add targeted save repo").unwrap();
    run_git(
        root,
        &["commit", "-m", "initial"],
        "git commit targeted save repo",
    )
    .unwrap();
}

fn write_test_lockfile(root: &Path, stages: &[(&str, u8)]) {
    let mut lockfile = Lockfile::new();
    for (name, byte) in stages {
        lockfile.stages.insert(
            StageName::parse_effective(name).unwrap(),
            crab_workflow::LockedStage {
                stage_hash: crab_types::workflow::StageHash([*byte; 32]),
                cmd: crate::workflow::cache::CachedCmd::Shell {
                    shell: "echo".to_owned(),
                },
                deps: Vec::new(),
                params: BTreeMap::new(),
                env: BTreeMap::new(),
                outs: Vec::new(),
                metrics: Vec::new(),
                plots: Vec::new(),
                executed_at: String::new(),
                duration_ms: 0,
                host_fingerprint: String::new(),
                attempts: 1,
                source: "Local".to_owned(),
            },
        );
    }
    lockfile.save(&root.join("crab.lock")).unwrap();
}

fn test_queue_entry(id: &str, status: ExpStatus) -> ExpQueueEntry {
    ExpQueueEntry {
        id: id.to_owned(),
        queued_at: "2026-06-17T00:00:00.000Z".to_owned(),
        base_commit: "0".repeat(40),
        name: None,
        message: None,
        param_overrides: BTreeMap::new(),
        targets: Vec::new(),
        recursive: false,
        single_item: false,
        downstream: false,
        force_downstream: false,
        pipeline: false,
        all_pipelines: false,
        glob: false,
        copy_paths: Vec::new(),
        status,
    }
}

fn test_exp_metadata(id: ExperimentId, base_commit: &str) -> ExperimentMetadata {
    ExperimentMetadata {
        schema_version: EXPERIMENT_METADATA_SCHEMA_VERSION,
        exp_id: id,
        base_commit: base_commit.to_owned(),
        queue_commit: None,
        name: None,
        message: None,
        status: "success".to_owned(),
        param_overrides: BTreeMap::new(),
        stages: BTreeMap::new(),
        metrics: BTreeMap::new(),
        cli_args: Vec::new(),
        host_fingerprint: "test".into(),
        started_at: "2024-01-01T00:00:00.000Z".into(),
        ended_at: None,
    }
}

#[test]
fn metadata_decoding_rejects_local_identity_and_schema_mismatches() {
    let tmp = tempfile::tempdir().unwrap();
    let id = ExperimentId::new_v7();
    for wrong_id in [false, true] {
        let mut metadata = test_exp_metadata(id, &"a".repeat(40));
        if wrong_id {
            metadata.exp_id = ExperimentId::new_v7();
        } else {
            metadata.schema_version = 2;
        }
        let path = meta_file_path(tmp.path(), &id);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, metadata.canonical_json().unwrap()).unwrap();
        let result = read_local_metadata(tmp.path(), &id);
        assert!(
            matches!(
                result,
                Err(CrabError::CorruptObject { .. }
                    | CrabError::WorkflowExperimentMetadataSchemaNewer { .. })
            ),
            "wrong_id={wrong_id}: {result:?}"
        );
    }
}

#[test]
fn metadata_decoding_preserves_json_cause_and_integrity_code() {
    let id = ExperimentId::new_v7();
    let error = CrabError::from(ExperimentMetadata::from_json(b"invalid", &id).unwrap_err());
    assert_eq!(error.code(), "CRAB-E0020");
    assert_eq!(crate::core::error_catalog::error_code(&error), error.code());
    let source = std::error::Error::source(&error).unwrap();
    assert!(
        source
            .source()
            .unwrap()
            .downcast_ref::<serde_json::Error>()
            .is_some()
    );
}

#[tokio::test]
async fn remote_metadata_identity_preserves_prefixed_diagnostics() {
    let id = ExperimentId::new_v7();
    let prefix = "repository";
    for wrong_id in [false, true] {
        let store = Store::new(std::sync::Arc::new(object_store::memory::InMemory::new()));
        let metadata = test_exp_metadata(
            if wrong_id { ExperimentId::new_v7() } else { id },
            &"a".repeat(40),
        );
        let hash = if wrong_id {
            metadata.content_hash().unwrap()
        } else {
            "00".repeat(32)
        };
        store
            .put(&remote_exp_meta_ref_path(prefix, &id), Bytes::from(hash))
            .await
            .unwrap();
        store
            .put(
                &remote_exp_meta_object_path(prefix, &id),
                Bytes::from(metadata.canonical_json().unwrap()),
            )
            .await
            .unwrap();
        let error = read_remote_metadata(&store, prefix, &id).await.unwrap_err();
        let expected_path = if wrong_id {
            remote_exp_meta_object_path(prefix, &id)
        } else {
            remote_exp_meta_ref_path(prefix, &id)
        };
        assert!(
            matches!(error, CrabError::CorruptObject { ref path, .. } if path == expected_path.as_ref()),
            "wrong_id={wrong_id}: {error:?}"
        );
    }
}

async fn write_remote_metadata_for_test(
    store: &Store,
    prefix: &str,
    metadata: &ExperimentMetadata,
) {
    let meta_bytes = metadata.canonical_json().unwrap();
    let meta_hash = metadata.content_hash().unwrap();
    store
        .put(
            &remote_exp_meta_object_path(prefix, &metadata.exp_id),
            Bytes::from(meta_bytes),
        )
        .await
        .unwrap();
    store
        .put(
            &remote_exp_stage_refs_object_path(prefix, &metadata.exp_id),
            Bytes::from(experiment_stage_refs_json(metadata).unwrap()),
        )
        .await
        .unwrap();
    store
        .put(
            &remote_exp_workspace_blob_path(prefix, &metadata.exp_id, "abc"),
            Bytes::from_static(b"workspace"),
        )
        .await
        .unwrap();
    store
        .put(
            &remote_exp_meta_ref_path(prefix, &metadata.exp_id),
            Bytes::from(meta_hash),
        )
        .await
        .unwrap();
}

fn init_three_commit_repo(root: &Path) {
    run_git(root, &["init", "--initial-branch=main"], "git init").unwrap();
    run_git(
        root,
        &["config", "user.email", "test@example.com"],
        "git config email",
    )
    .unwrap();
    run_git(root, &["config", "user.name", "Test"], "git config name").unwrap();
    run_git(
        root,
        &["config", "commit.gpgsign", "false"],
        "git config signing",
    )
    .unwrap();

    for idx in 0..3 {
        std::fs::write(root.join("tracked.txt"), format!("{idx}\n")).unwrap();
        run_git(root, &["add", "tracked.txt"], "git add tracked").unwrap();
        run_git(root, &["commit", "-m", "commit"], "git commit tracked").unwrap();
    }
}

fn git_rev_list(root: &Path, rev: &str) -> Vec<String> {
    let output = Command::new("git")
        .args(["rev-list", "--first-parent", rev])
        .current_dir(root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .output()
        .unwrap();
    assert!(output.status.success());
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(ToOwned::to_owned)
        .collect()
}

#[test]
fn diff_args_reject_markdown_with_json() {
    let err = DiffArgs::try_parse_from(["diff", "--json", "--md", "a", "b"]).unwrap_err();
    assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);
}

#[test]
fn diff_args_accept_dvc_output_flags() {
    let args = DiffArgs::try_parse_from([
        "diff",
        "--all",
        "--param-deps",
        "--no-path",
        "--precision",
        "3",
        "old",
        "new",
    ])
    .unwrap();
    assert!(args.all);
    assert!(args.param_deps);
    assert!(args.no_path);
    assert_eq!(args.precision, 3);
    assert_eq!(args.id_a, "old");
    assert_eq!(args.id_b, "new");
}

#[test]
fn remove_args_accept_dvc_queue_history_and_remote_flags() {
    let args = RemoveArgs::try_parse_from(["remove", "--queue", "01931b9e"]).unwrap();
    assert!(args.queue);
    assert_eq!(args.ids, vec!["01931b9e"]);

    let args = RemoveArgs::try_parse_from(["remove", "--rev", "HEAD~1", "--num", "-1"]).unwrap();
    assert_eq!(args.rev.as_deref(), Some("HEAD~1"));
    assert_eq!(args.limit, Some(-1));

    let args = RemoveArgs::try_parse_from(["remove", "-g", "origin", "winner"]).unwrap();
    assert_eq!(args.git_remote.as_deref(), Some("origin"));
    assert_eq!(args.ids, vec!["winner"]);
}

#[test]
fn show_args_accept_no_id_and_dvc_list_aliases() {
    let args = ShowArgs::try_parse_from([
        "show",
        "--all-commits",
        "--all-branches",
        "--all-tags",
        "--rev",
        "HEAD~1",
        "--num",
        "2",
        "--no-pager",
        "--md",
        "--sort-by",
        "model.lr",
        "--sort-order",
        "asc",
        "--precision",
        "3",
        "--only-changed",
        "--param-deps",
        "--sha",
        "--hide-failed",
        "--hide-queued",
        "--hide-workspace",
        "--force",
        "--drop",
        "seed",
        "--keep",
        "model.lr",
    ])
    .unwrap();
    assert!(args.id.is_none());
    assert!(args.all);
    assert!(args.all_branches);
    assert!(args.all_tags);
    assert_eq!(args.rev.as_deref(), Some("HEAD~1"));
    assert_eq!(args.limit, Some(2));
    assert!(args.no_pager);
    assert!(args.md);
    assert_eq!(args.sort_by.as_deref(), Some("model.lr"));
    assert_eq!(args.sort_order, Some(ExpShowSortOrder::Asc));
    assert_eq!(args.precision, Some(3));
    assert!(args.only_changed);
    assert!(args.param_deps);
    assert!(args.sha);
    assert!(args.hide_failed);
    assert!(args.hide_queued);
    assert!(args.hide_workspace);
    assert!(args.force);
    assert_eq!(args.drop, vec!["seed"]);
    assert_eq!(args.keep, vec!["model.lr"]);
}

#[test]
fn show_args_accept_dvc_negative_num_as_unbounded() {
    let args = ShowArgs::try_parse_from(["show", "--num", "-1"]).unwrap();
    assert_eq!(args.limit, Some(-1));
    assert_eq!(normalized_show_limit(args.limit), None);
}

#[test]
fn show_rejects_list_selectors_with_detail_id() {
    let tmp = tempfile::tempdir().unwrap();
    let args = ShowArgs {
        id: Some("01931b9e-4b3c-7b2a-b9f0-0123456789ab".to_owned()),
        all: true,
        all_branches: false,
        all_tags: false,
        rev: None,
        limit: None,
        no_pager: false,
        json: false,
        md: false,
        csv: false,
        sort_by: None,
        sort_order: None,
        precision: None,
        only_changed: false,
        param_deps: false,
        sha: false,
        hide_failed: false,
        hide_queued: false,
        hide_workspace: false,
        force: false,
        drop: Vec::new(),
        keep: Vec::new(),
    };
    let err = run_exp_show(&args, tmp.path()).unwrap_err();
    assert!(matches!(err, CrabError::Configuration { .. }));
}

#[test]
fn parse_overrides_accepts_remove_without_equals() {
    let out =
        parse_overrides(&["~model.dropout".into(), "custom.yaml:~data.window".into()]).unwrap();
    assert_eq!(out.get("~model.dropout").map(String::as_str), Some(""));
    assert_eq!(
        out.get("custom.yaml:~data.window").map(String::as_str),
        Some("")
    );
}

#[test]
fn parse_overrides_rejects_missing_equals() {
    let err = parse_overrides(&["bad".into()]).unwrap_err();
    assert!(matches!(err, CrabError::Configuration { .. }));
}

#[test]
fn parse_overrides_rejects_empty_key() {
    let err = parse_overrides(&["=value".into()]).unwrap_err();
    assert!(matches!(err, CrabError::Configuration { .. }));
}

#[test]
fn parse_overrides_rejects_repeated_keys() {
    let err = parse_overrides(&["a=1".into(), "a=2".into()]).unwrap_err();
    assert!(matches!(err, CrabError::Configuration { .. }));
}

#[test]
fn normalize_experiment_name_rejects_blank_labels() {
    let err = normalize_experiment_name("  ", "exp rename").unwrap_err();
    assert!(matches!(err, CrabError::Configuration { .. }));
    assert_eq!(
        normalize_experiment_name(" winner ", "exp rename").unwrap(),
        "winner"
    );
}

#[test]
fn diff_detects_param_changes() {
    let id_a = ExperimentId::new_v7();
    std::thread::sleep(std::time::Duration::from_millis(2));
    let id_b = ExperimentId::new_v7();

    let mut a_overrides = BTreeMap::new();
    a_overrides.insert("lr".into(), "0.1".into());
    a_overrides.insert("dropout".into(), "0.2".into());
    let mut b_overrides = BTreeMap::new();
    b_overrides.insert("lr".into(), "0.2".into()); // changed
    b_overrides.insert("epochs".into(), "10".into()); // added

    let make = |id: ExperimentId, overrides: BTreeMap<String, String>| ExperimentMetadata {
        schema_version: EXPERIMENT_METADATA_SCHEMA_VERSION,
        exp_id: id,
        base_commit: "0".repeat(40),
        queue_commit: None,
        name: None,
        message: None,
        status: "success".to_owned(),
        param_overrides: overrides,
        stages: BTreeMap::new(),
        metrics: BTreeMap::new(),
        cli_args: Vec::new(),
        host_fingerprint: "test".into(),
        started_at: "2024-01-01T00:00:00.000Z".into(),
        ended_at: None,
    };

    let a = make(id_a, a_overrides);
    let b = make(id_b, b_overrides);
    let diff = build_diff_payload(&a, &b, false);

    assert_eq!(diff.params_added.get("epochs").unwrap(), "10");
    assert_eq!(diff.params_removed.get("dropout").unwrap(), "0.2");
    let (old, new) = diff.params_changed.get("lr").unwrap();
    assert_eq!(old, "0.1");
    assert_eq!(new, "0.2");
    assert!(diff.params_unchanged.is_empty());
}

#[test]
fn diff_all_includes_unchanged_params_stages_and_metrics() {
    let id_a = ExperimentId::new_v7();
    std::thread::sleep(std::time::Duration::from_millis(2));
    let id_b = ExperimentId::new_v7();
    let make = |id: ExperimentId| ExperimentMetadata {
        schema_version: EXPERIMENT_METADATA_SCHEMA_VERSION,
        exp_id: id,
        base_commit: "0".repeat(40),
        queue_commit: None,
        name: None,
        message: None,
        status: "success".to_owned(),
        param_overrides: BTreeMap::from([
            ("params.yaml:model.lr".to_owned(), "0.1".to_owned()),
            ("seed".to_owned(), "42".to_owned()),
        ]),
        stages: BTreeMap::from([("train".to_owned(), "aa".repeat(32))]),
        metrics: BTreeMap::from([(
            "metrics.json".to_owned(),
            serde_json::json!({ "accuracy": 0.9 }),
        )]),
        cli_args: Vec::new(),
        host_fingerprint: "test".into(),
        started_at: "2024-01-01T00:00:00.000Z".into(),
        ended_at: None,
    };
    let diff = build_diff_payload(&make(id_a), &make(id_b), true);
    let expected_stage = "aa".repeat(32);

    assert_eq!(
        diff.params_unchanged
            .get("params.yaml:model.lr")
            .map(String::as_str),
        Some("0.1")
    );
    assert_eq!(
        diff.stages_unchanged.get("train").map(String::as_str),
        Some(expected_stage.as_str())
    );
    assert_eq!(
        diff.metrics_unchanged.get("metrics.json"),
        Some(&serde_json::json!({ "accuracy": 0.9 }))
    );
}

#[test]
fn diff_markdown_renders_tables_with_metric_precision() {
    let mut params_added = BTreeMap::new();
    params_added.insert("epochs".to_owned(), "10".to_owned());
    let mut params_changed = BTreeMap::new();
    params_changed.insert("lr".to_owned(), ("0.1".to_owned(), "0.2".to_owned()));
    let mut stages_changed = BTreeMap::new();
    stages_changed.insert(
        "train".to_owned(),
        (Some("old-stage".to_owned()), Some("new-stage".to_owned())),
    );
    let mut metrics_changed = BTreeMap::new();
    metrics_changed.insert(
        "metrics.json:accuracy".to_owned(),
        (
            Some(serde_json::json!(0.123_456)),
            Some(serde_json::json!(0.987_654)),
        ),
    );

    let payload = ExpDiffPayload {
        id_a: "01931b9e-4b3c-7b2a-b9f0-0123456789ab".to_owned(),
        id_b: "01931b9e-4b3c-7b2a-b9f0-1123456789ab".to_owned(),
        params_added,
        params_removed: BTreeMap::new(),
        params_changed,
        params_unchanged: BTreeMap::new(),
        stages_changed,
        stages_unchanged: BTreeMap::new(),
        metrics_changed,
        metrics_unchanged: BTreeMap::new(),
    };

    let rendered = render_exp_diff_markdown(
        &payload,
        ExpDiffRenderOptions {
            markdown: true,
            precision: 2,
            include_unchanged: false,
            no_path: false,
        },
    );

    assert!(rendered.contains("| Change | Key | Old | New |"));
    assert!(rendered.contains("| added | epochs |  | 10 |"));
    assert!(rendered.contains("| changed | lr | 0.1 | 0.2 |"));
    assert!(rendered.contains("| train | old-stage | new-stage |"));
    assert!(rendered.contains("| metrics.json:accuracy | 0.12 | 0.99 | 0.86 |"));
}

#[test]
fn diff_markdown_no_path_strips_file_prefixes() {
    let payload = ExpDiffPayload {
        id_a: "01931b9e-4b3c-7b2a-b9f0-0123456789ab".to_owned(),
        id_b: "01931b9e-4b3c-7b2a-b9f0-1123456789ab".to_owned(),
        params_added: BTreeMap::new(),
        params_removed: BTreeMap::new(),
        params_changed: BTreeMap::from([(
            "params.yaml:model.lr".to_owned(),
            ("0.1".to_owned(), "0.2".to_owned()),
        )]),
        params_unchanged: BTreeMap::new(),
        stages_changed: BTreeMap::new(),
        stages_unchanged: BTreeMap::new(),
        metrics_changed: BTreeMap::from([(
            "metrics.json:accuracy".to_owned(),
            (Some(serde_json::json!(0.1)), Some(serde_json::json!(0.2))),
        )]),
        metrics_unchanged: BTreeMap::new(),
    };

    let rendered = render_exp_diff_markdown(
        &payload,
        ExpDiffRenderOptions {
            markdown: true,
            precision: 2,
            include_unchanged: false,
            no_path: true,
        },
    );

    assert!(rendered.contains("| changed | model.lr | 0.1 | 0.2 |"));
    assert!(rendered.contains("| accuracy | 0.1 | 0.2 | 0.1 |"));
    assert!(!rendered.contains("params.yaml:model.lr"));
    assert!(!rendered.contains("metrics.json:accuracy"));
}

#[test]
fn show_summaries_sort_by_metric_key() {
    let tmp = tempfile::tempdir().unwrap();
    let make_meta = |value: f64| {
        let id = ExperimentId::new_v7();
        let mut metrics = BTreeMap::new();
        metrics.insert(
            "metrics.json".to_owned(),
            serde_json::json!({ "accuracy": value }),
        );
        ExperimentMetadata {
            schema_version: EXPERIMENT_METADATA_SCHEMA_VERSION,
            exp_id: id,
            base_commit: "0".repeat(40),
            queue_commit: None,
            name: None,
            message: None,
            status: "success".to_owned(),
            param_overrides: BTreeMap::new(),
            stages: BTreeMap::new(),
            metrics,
            cli_args: Vec::new(),
            host_fingerprint: "test".into(),
            started_at: "2024-01-01T00:00:00.000Z".into(),
            ended_at: None,
        }
    };
    let lower = make_meta(0.9);
    std::thread::sleep(std::time::Duration::from_millis(2));
    let higher = make_meta(0.95);
    write_local_metadata(tmp.path(), &higher).unwrap();
    write_local_metadata(tmp.path(), &lower).unwrap();

    let summaries = collect_show_summaries(
        tmp.path(),
        None,
        Some("metrics.json:accuracy"),
        ExpShowSortOrder::Asc,
        false,
    )
    .unwrap();

    assert_eq!(summaries[0].id, lower.exp_id.to_string());
    assert_eq!(summaries[1].id, higher.exp_id.to_string());
}

#[test]
fn show_summaries_sort_by_message() {
    let tmp = tempfile::tempdir().unwrap();
    let make_meta = |message: &str| ExperimentMetadata {
        schema_version: EXPERIMENT_METADATA_SCHEMA_VERSION,
        exp_id: ExperimentId::new_v7(),
        base_commit: "0".repeat(40),
        queue_commit: None,
        name: None,
        message: Some(message.to_owned()),
        status: "success".to_owned(),
        param_overrides: BTreeMap::new(),
        stages: BTreeMap::new(),
        metrics: BTreeMap::new(),
        cli_args: Vec::new(),
        host_fingerprint: "test".into(),
        started_at: "2024-01-01T00:00:00.000Z".into(),
        ended_at: None,
    };
    let beta = make_meta("beta");
    std::thread::sleep(std::time::Duration::from_millis(2));
    let alpha = make_meta("alpha");
    write_local_metadata(tmp.path(), &beta).unwrap();
    write_local_metadata(tmp.path(), &alpha).unwrap();

    let summaries = collect_show_summaries(
        tmp.path(),
        None,
        Some("message"),
        ExpShowSortOrder::Asc,
        false,
    )
    .unwrap();

    assert_eq!(summaries[0].id, alpha.exp_id.to_string());
    assert_eq!(summaries[1].id, beta.exp_id.to_string());
}

#[test]
fn show_summaries_hide_failed_uses_metadata_status() {
    let tmp = tempfile::tempdir().unwrap();
    let make_meta = |status: &str| ExperimentMetadata {
        schema_version: EXPERIMENT_METADATA_SCHEMA_VERSION,
        exp_id: ExperimentId::new_v7(),
        base_commit: "0".repeat(40),
        queue_commit: None,
        name: None,
        message: None,
        status: status.to_owned(),
        param_overrides: BTreeMap::new(),
        stages: BTreeMap::new(),
        metrics: BTreeMap::new(),
        cli_args: Vec::new(),
        host_fingerprint: "test".into(),
        started_at: "2024-01-01T00:00:00.000Z".into(),
        ended_at: None,
    };
    let failed = make_meta("failed");
    std::thread::sleep(std::time::Duration::from_millis(2));
    let success = make_meta("success");
    write_local_metadata(tmp.path(), &failed).unwrap();
    write_local_metadata(tmp.path(), &success).unwrap();

    let summaries =
        collect_show_summaries(tmp.path(), None, None, ExpShowSortOrder::Desc, true).unwrap();

    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].id, success.exp_id.to_string());
    assert_eq!(summaries[0].status, "success");
}

#[test]
fn promote_branch_name_uses_valid_name_or_id_fallback() {
    let id = ExperimentId::new_v7();
    let mut meta = ExperimentMetadata {
        schema_version: EXPERIMENT_METADATA_SCHEMA_VERSION,
        exp_id: id,
        base_commit: "0".repeat(40),
        queue_commit: None,
        name: Some("winner".to_owned()),
        message: None,
        status: "success".to_owned(),
        param_overrides: BTreeMap::new(),
        stages: BTreeMap::new(),
        metrics: BTreeMap::new(),
        cli_args: Vec::new(),
        host_fingerprint: "test".into(),
        started_at: "2024-01-01T00:00:00.000Z".into(),
        ended_at: None,
    };
    let args = PromoteArgs {
        result_digest: None,
        id: id.to_string(),
        branch_name: None,
        branch: None,
        json: false,
    };
    assert_eq!(promote_branch_name(&args, &meta), "winner");

    meta.name = Some("bad branch name".to_owned());
    assert_eq!(
        promote_branch_name(&args, &meta),
        format!("exp-{}", &id.to_string()[..12])
    );
}

#[test]
fn show_column_filters_drop_unchanged_keys_and_keep_overrides_drop() {
    let mut summaries = vec![
        ExpSummary {
            id: "a".to_owned(),
            name: Some("small-lr".to_owned()),
            message: None,
            started_at: "2024-01-01T00:00:00.000Z".to_owned(),
            base_commit: "0".repeat(40),
            status: "success".to_owned(),
            stages: 1,
            params: BTreeMap::from([
                ("model.lr".to_owned(), "0.001".to_owned()),
                ("model.seed".to_owned(), "42".to_owned()),
                ("data.window".to_owned(), "30".to_owned()),
            ]),
            metrics: BTreeMap::from([
                ("metrics.json:accuracy".to_owned(), serde_json::json!(0.9)),
                ("metrics.json:loss".to_owned(), serde_json::json!(0.2)),
            ]),
            metrics_keys: vec!["metrics.json".to_owned()],
        },
        ExpSummary {
            id: "b".to_owned(),
            name: Some("large-lr".to_owned()),
            message: None,
            started_at: "2024-01-01T00:00:01.000Z".to_owned(),
            base_commit: "1".repeat(40),
            status: "success".to_owned(),
            stages: 1,
            params: BTreeMap::from([
                ("model.lr".to_owned(), "0.002".to_owned()),
                ("model.seed".to_owned(), "42".to_owned()),
                ("data.window".to_owned(), "30".to_owned()),
            ]),
            metrics: BTreeMap::from([
                ("metrics.json:accuracy".to_owned(), serde_json::json!(0.9)),
                ("metrics.json:loss".to_owned(), serde_json::json!(0.1)),
            ]),
            metrics_keys: vec!["metrics.json".to_owned()],
        },
    ];
    let filters = ExpShowColumnFilters {
        only_changed: true,
        drop: vec![Regex::new("model").unwrap()],
        keep: vec![Regex::new("model\\.lr").unwrap()],
    };

    apply_show_column_filters(&mut summaries, &filters);

    for summary in &summaries {
        assert!(summary.params.contains_key("model.lr"));
        assert!(!summary.params.contains_key("model.seed"));
        assert!(!summary.params.contains_key("data.window"));
        assert!(!summary.metrics.contains_key("metrics.json:accuracy"));
        assert!(summary.metrics.contains_key("metrics.json:loss"));
    }
}

#[test]
fn read_local_metadata_missing_returns_not_found() {
    let tmp = tempfile::tempdir().unwrap();
    let id = ExperimentId::new_v7();
    let err = read_local_metadata(tmp.path(), &id).unwrap_err();
    assert!(matches!(err, CrabError::ExperimentNotFound { .. }));
}

#[test]
fn write_then_read_metadata_round_trips() {
    let tmp = tempfile::tempdir().unwrap();
    let id = ExperimentId::new_v7();
    let meta = ExperimentMetadata {
        schema_version: EXPERIMENT_METADATA_SCHEMA_VERSION,
        exp_id: id,
        base_commit: "a".repeat(40),
        queue_commit: None,
        name: Some("round-trip".to_owned()),
        message: Some("tracked message".to_owned()),
        status: "success".to_owned(),
        param_overrides: BTreeMap::new(),
        stages: BTreeMap::new(),
        metrics: BTreeMap::new(),
        cli_args: Vec::new(),
        host_fingerprint: "test".into(),
        started_at: "2024-01-01T00:00:00.000Z".into(),
        ended_at: None,
    };
    write_local_metadata(tmp.path(), &meta).unwrap();
    let round = read_local_metadata(tmp.path(), &id).unwrap();
    assert_eq!(round, meta);
}

#[test]
fn exp_remove_resolves_exact_experiment_names() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let id_named = ExperimentId::new_v7();
    let id_other = ExperimentId::new_v7();
    let mut named = test_exp_metadata(id_named, &"a".repeat(40));
    named.name = Some("major-mela".to_owned());
    write_local_metadata(root, &named).unwrap();
    write_local_metadata(root, &test_exp_metadata(id_other, &"b".repeat(40))).unwrap();

    let payload = run_exp_remove_local(
        &RemoveArgs::try_parse_from(["remove", "major-mela"]).unwrap(),
        root,
    )
    .unwrap();

    assert_eq!(payload.removed, vec![id_named.to_string()]);
    assert_eq!(payload.kept, vec![id_other.to_string()]);
    assert!(!meta_file_path(root, &id_named).exists());
    assert!(meta_file_path(root, &id_other).exists());
}

#[test]
fn exp_remove_queue_removes_pending_entries_only() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let pending = ExperimentId::new_v7().to_string();
    let done = ExperimentId::new_v7().to_string();
    let running = ExperimentId::new_v7().to_string();
    let queue = ExpQueue::new(crate::cmd::exp_queue::queue_dir(root));
    queue
        .enqueue(&test_queue_entry(&pending, ExpStatus::Pending))
        .unwrap();
    queue
        .enqueue(&test_queue_entry(&done, ExpStatus::Done))
        .unwrap();
    queue
        .enqueue(&test_queue_entry(&running, ExpStatus::Running))
        .unwrap();

    let payload = run_exp_remove_local(
        &RemoveArgs::try_parse_from(["remove", "--queue"]).unwrap(),
        root,
    )
    .unwrap();

    assert_eq!(payload.removed_queue, vec![pending.clone()]);
    let remaining: BTreeSet<String> = queue
        .list_all()
        .unwrap()
        .into_iter()
        .map(|entry| entry.id)
        .collect();
    assert_eq!(remaining, BTreeSet::from([done, running]));
}

#[test]
fn exp_remove_explicit_pending_queue_id_without_queue() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let pending = ExperimentId::new_v7().to_string();
    let queue = ExpQueue::new(crate::cmd::exp_queue::queue_dir(root));
    queue
        .enqueue(&test_queue_entry(&pending, ExpStatus::Pending))
        .unwrap();

    let payload = run_exp_remove_local(
        &RemoveArgs::try_parse_from(["remove", &pending[..12]]).unwrap(),
        root,
    )
    .unwrap();

    assert_eq!(payload.removed_queue, vec![pending]);
    assert!(queue.list_all().unwrap().is_empty());
}

#[test]
fn exp_remove_rev_num_selects_first_parent_base_commits() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    init_three_commit_repo(root);
    let commits = git_rev_list(root, "HEAD");
    assert_eq!(commits.len(), 3);
    let id_head = ExperimentId::new_v7();
    std::thread::sleep(std::time::Duration::from_millis(2));
    let id_parent = ExperimentId::new_v7();
    std::thread::sleep(std::time::Duration::from_millis(2));
    let id_oldest = ExperimentId::new_v7();
    write_local_metadata(root, &test_exp_metadata(id_head, &commits[0])).unwrap();
    write_local_metadata(root, &test_exp_metadata(id_parent, &commits[1])).unwrap();
    write_local_metadata(root, &test_exp_metadata(id_oldest, &commits[2])).unwrap();

    let payload = run_exp_remove_local(
        &RemoveArgs::try_parse_from(["remove", "--rev", "HEAD", "--num", "2", "--dry-run"])
            .unwrap(),
        root,
    )
    .unwrap();
    let removed: BTreeSet<String> = payload.removed.into_iter().collect();

    assert_eq!(
        removed,
        BTreeSet::from([id_head.to_string(), id_parent.to_string()])
    );
    assert_eq!(payload.kept, vec![id_oldest.to_string()]);
}

#[tokio::test]
async fn exp_remove_remote_deletes_named_experiment_refs_and_objects() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let inner: std::sync::Arc<dyn object_store::ObjectStore> =
        std::sync::Arc::new(object_store::memory::InMemory::new());
    let store = Store::new(inner);
    let prefix = "team/project";
    let id_removed = ExperimentId::new_v7();
    let id_kept = ExperimentId::new_v7();
    let mut removed = test_exp_metadata(id_removed, &"a".repeat(40));
    removed.name = Some("urban-sign".to_owned());
    let mut kept = test_exp_metadata(id_kept, &"b".repeat(40));
    kept.name = Some("conic-ease".to_owned());
    write_remote_metadata_for_test(&store, prefix, &removed).await;
    write_remote_metadata_for_test(&store, prefix, &kept).await;
    store
        .put(
            &remote_exp_checkpoint_path(prefix, &id_removed, "train.json"),
            Bytes::from_static(b"checkpoint"),
        )
        .await
        .unwrap();
    let cancel = CancellationToken::new();

    let payload = remove_remote_experiments(
        &store,
        prefix,
        &RemoveArgs::try_parse_from(["remove", "-g", "crab://bucket/repo", "urban-sign"]).unwrap(),
        root,
        &cancel,
    )
    .await
    .unwrap();

    assert_eq!(payload.removed_remote, vec![id_removed.to_string()]);
    assert_eq!(payload.kept_remote, vec![id_kept.to_string()]);
    assert!(
        !remote_object_exists(&store, &remote_exp_meta_ref_path(prefix, &id_removed))
            .await
            .unwrap()
    );
    assert!(
        !remote_object_exists(&store, &remote_exp_meta_object_path(prefix, &id_removed))
            .await
            .unwrap()
    );
    assert!(
        !remote_object_exists(
            &store,
            &remote_exp_workspace_blob_path(prefix, &id_removed, "abc")
        )
        .await
        .unwrap()
    );
    assert!(
        !remote_object_exists(
            &store,
            &remote_exp_checkpoint_path(prefix, &id_removed, "train.json")
        )
        .await
        .unwrap()
    );
    assert!(
        remote_object_exists(&store, &remote_exp_meta_ref_path(prefix, &id_kept))
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn exp_remove_remote_keep_rev_num_keeps_selected_baselines() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    init_three_commit_repo(root);
    let commits = git_rev_list(root, "HEAD");
    assert_eq!(commits.len(), 3);
    let inner: std::sync::Arc<dyn object_store::ObjectStore> =
        std::sync::Arc::new(object_store::memory::InMemory::new());
    let store = Store::new(inner);
    let prefix = "team/project";
    let id_head = ExperimentId::new_v7();
    std::thread::sleep(std::time::Duration::from_millis(2));
    let id_parent = ExperimentId::new_v7();
    std::thread::sleep(std::time::Duration::from_millis(2));
    let id_oldest = ExperimentId::new_v7();
    write_remote_metadata_for_test(&store, prefix, &test_exp_metadata(id_head, &commits[0])).await;
    write_remote_metadata_for_test(&store, prefix, &test_exp_metadata(id_parent, &commits[1]))
        .await;
    write_remote_metadata_for_test(&store, prefix, &test_exp_metadata(id_oldest, &commits[2]))
        .await;
    let cancel = CancellationToken::new();

    let payload = remove_remote_experiments(
        &store,
        prefix,
        &RemoveArgs::try_parse_from([
            "remove",
            "-g",
            "crab://bucket/repo",
            "--rev",
            "HEAD",
            "--num",
            "2",
            "--keep",
            "--dry-run",
        ])
        .unwrap(),
        root,
        &cancel,
    )
    .await
    .unwrap();
    let removed: BTreeSet<String> = payload.removed_remote.into_iter().collect();
    let kept: BTreeSet<String> = payload.kept_remote.into_iter().collect();

    assert_eq!(removed, BTreeSet::from([id_oldest.to_string()]));
    assert_eq!(
        kept,
        BTreeSet::from([id_head.to_string(), id_parent.to_string()])
    );
    assert!(
        remote_object_exists(&store, &remote_exp_meta_ref_path(prefix, &id_oldest))
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn push_pull_round_trips_metadata_and_apply_snapshot() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_root = tmp.path();
    let inner: std::sync::Arc<dyn object_store::ObjectStore> =
        std::sync::Arc::new(object_store::memory::InMemory::new());
    let store = Store::new(inner);
    let prefix = "team/project";
    let id = ExperimentId::new_v7();
    let mut stages = BTreeMap::new();
    stages.insert("train".to_owned(), "ab".repeat(32));
    let meta = ExperimentMetadata {
        schema_version: EXPERIMENT_METADATA_SCHEMA_VERSION,
        exp_id: id,
        base_commit: "a".repeat(40),
        queue_commit: None,
        name: Some("remote-round-trip".to_owned()),
        message: None,
        status: "success".to_owned(),
        param_overrides: BTreeMap::from([("model.lr".to_owned(), "0.007".to_owned())]),
        stages,
        metrics: BTreeMap::from([(
            "metrics.json".to_owned(),
            serde_json::json!({ "accuracy": 0.98 }),
        )]),
        cli_args: vec!["exp".to_owned(), "run".to_owned()],
        host_fingerprint: "test".into(),
        started_at: "2024-01-01T00:00:00.000Z".into(),
        ended_at: Some("2024-01-01T00:00:01.000Z".into()),
    };
    write_local_metadata(repo_root, &meta).unwrap();

    let snapshot_dir = workspace_dir_path(repo_root, &id);
    fs::create_dir_all(snapshot_dir.join("nested")).unwrap();
    fs::write(snapshot_dir.join("params.yaml"), "model:\n  lr: 0.007\n").unwrap();
    fs::write(snapshot_dir.join("nested/out.txt"), "score=0.98\n").unwrap();
    let local_manifest = ExpWorkspaceManifest {
        deleted: vec![PathBuf::from("obsolete.txt")],
    };
    fs::write(
        workspace_manifest_path(repo_root, &id),
        serde_json::to_vec(&local_manifest).unwrap(),
    )
    .unwrap();

    let pushed = push_experiments_to_remote(
        &store,
        prefix,
        repo_root,
        &[id],
        false,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(pushed.pushed, vec![id.to_string()]);
    assert!(pushed.skipped.is_empty());

    let resolved =
        resolve_remote_experiment_ids(&store, prefix, &[id.to_string()[..12].to_owned()], false)
            .await
            .unwrap();
    assert_eq!(resolved, vec![id]);

    // An older remote may have the experiment ref but no workflow root
    // registration yet. A no-op push must repair that protection before
    // reporting the experiment as skipped.
    let storage = store.as_storage().clone();
    let registry_router = crab_storage::StoreLayout::new(storage.clone(), prefix.to_owned());
    crab_metadata::ref_registry::deregister_repo(&storage, &registry_router, prefix)
        .await
        .unwrap();
    let skipped = push_experiments_to_remote(
        &store,
        prefix,
        repo_root,
        &[id],
        false,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    assert!(skipped.pushed.is_empty());
    assert_eq!(skipped.skipped, vec![id.to_string()]);

    remove_experiment_files(repo_root, &id).unwrap();
    fs::write(repo_root.join("obsolete.txt"), "stale local file\n").unwrap();

    let remote = ExperimentRemote {
        store: store.clone(),
        prefix: prefix.to_owned(),
        primary_fallback: None,
    };
    let pulled = pull_experiments_from_remote(&remote, repo_root, &[id], false)
        .await
        .unwrap();
    assert_eq!(pulled.pulled, vec![id.to_string()]);
    assert!(pulled.skipped.is_empty());
    assert_eq!(read_local_metadata(repo_root, &id).unwrap(), meta);

    let apply = run_exp_apply(
        &ApplyArgs {
            result_digest: None,
            id: id.to_string(),
            checkpoint: None,
            json: false,
        },
        repo_root,
    )
    .unwrap();
    assert!(
        apply
            .applied
            .iter()
            .any(|path| path == Path::new("params.yaml")),
    );
    assert!(
        apply
            .deleted
            .iter()
            .any(|path| path == Path::new("obsolete.txt")),
    );
    assert_eq!(
        fs::read_to_string(repo_root.join("params.yaml")).unwrap(),
        "model:\n  lr: 0.007\n",
    );
    assert_eq!(
        fs::read_to_string(repo_root.join("nested/out.txt")).unwrap(),
        "score=0.98\n",
    );
    assert!(!repo_root.join("obsolete.txt").exists());

    let (stage_refs, _) = store
        .get_with_etag(&remote_exp_stage_refs_object_path(prefix, &id))
        .await
        .unwrap();
    let refs: Vec<String> = serde_json::from_slice(&stage_refs).unwrap();
    assert_eq!(refs, vec!["ab".repeat(32)]);
    let storage = store.as_storage().clone();
    let registry_router = crab_storage::StoreLayout::new(storage.clone(), prefix.to_owned());
    let registry = crab_metadata::ref_registry::load_ref_registry(&storage, &registry_router)
        .await
        .unwrap();
    assert_eq!(
        registry.workflow_experiment_ids[prefix],
        vec![id.to_string()]
    );
    assert_eq!(
        registry.workflow_stage_hashes[prefix],
        vec!["ab".repeat(32)]
    );
}

#[tokio::test]
async fn push_pull_round_trips_checkpoint_lineage_and_objects() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_root = tmp.path();
    let inner: std::sync::Arc<dyn object_store::ObjectStore> =
        std::sync::Arc::new(object_store::memory::InMemory::new());
    let store = Store::new(inner);
    let prefix = "team/checkpoints";
    let id = ExperimentId::new_v7();
    let metadata = ExperimentMetadata {
        schema_version: EXPERIMENT_METADATA_SCHEMA_VERSION,
        exp_id: id,
        base_commit: "c".repeat(40),
        queue_commit: None,
        name: Some("checkpoint-transport".to_owned()),
        message: None,
        status: "failed".to_owned(),
        param_overrides: BTreeMap::new(),
        stages: BTreeMap::new(),
        metrics: BTreeMap::new(),
        cli_args: vec!["exp".to_owned(), "run".to_owned()],
        host_fingerprint: "test".to_owned(),
        started_at: "2024-01-01T00:00:00.000Z".to_owned(),
        ended_at: None,
    };
    write_local_metadata(repo_root, &metadata).unwrap();
    fs::create_dir_all(workspace_dir_path(repo_root, &id)).unwrap();
    fs::write(
        workspace_dir_path(repo_root, &id).join("model.bin"),
        b"checkpoint",
    )
    .unwrap();
    fs::write(
        workspace_manifest_path(repo_root, &id),
        serde_json::to_vec(&ExpWorkspaceManifest {
            deleted: Vec::new(),
        })
        .unwrap(),
    )
    .unwrap();

    let payload_hash = format!("b3:{}", blake3::hash(b"checkpoint").to_hex());
    let state_root = checkpoint_state_dir(repo_root, &id);
    let payload = state_root
        .join("objects")
        .join(payload_hash.strip_prefix("b3:").unwrap())
        .join("payload");
    fs::create_dir_all(payload.parent().unwrap()).unwrap();
    fs::write(&payload, b"checkpoint").unwrap();
    let mut lineage = CheckpointLineage::default();
    lineage
        .append(CheckpointRecord {
            schema_version: CHECKPOINT_SCHEMA_VERSION,
            id: "checkpoint-0".to_owned(),
            experiment: id.to_string(),
            stage: "train".to_owned(),
            sequence: 0,
            parent: None,
            request_nonce: Some("01".repeat(32)),
            stage_hash: format!("b3:{}", "aa".repeat(32)),
            created_at_unix_ms: 0,
            outputs: BTreeMap::from([("model.bin".to_owned(), payload_hash.clone())]),
            metrics: BTreeMap::new(),
            terminal: false,
            resumable: true,
        })
        .unwrap();
    lineage.save_atomic(&state_root.join("train.json")).unwrap();

    push_experiments_to_remote(
        &store,
        prefix,
        repo_root,
        &[id],
        false,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    remove_experiment_files(repo_root, &id).unwrap();

    let remote = ExperimentRemote {
        store,
        prefix: prefix.to_owned(),
        primary_fallback: None,
    };
    pull_experiments_from_remote(&remote, repo_root, &[id], false)
        .await
        .unwrap();
    let restored =
        CheckpointLineage::load(&checkpoint_state_dir(repo_root, &id).join("train.json")).unwrap();
    assert_eq!(restored.records.len(), 1);
    assert_eq!(restored.records[0].outputs["model.bin"], payload_hash);
    assert_eq!(
        fs::read(
            checkpoint_state_dir(repo_root, &id)
                .join("objects")
                .join(payload_hash.strip_prefix("b3:").unwrap())
                .join("payload"),
        )
        .unwrap(),
        b"checkpoint"
    );
}

#[tokio::test]
async fn exp_pull_uses_primary_when_saved_replica_has_only_metadata() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    let primary = Store::new(std::sync::Arc::new(object_store::memory::InMemory::new()));
    let replica = Store::new(std::sync::Arc::new(object_store::memory::InMemory::new()));
    let prefix = "team/experiments";
    let id = ExperimentId::new_v7();
    let mut metadata = test_exp_metadata(id, &"a".repeat(40));
    metadata.status = "saved".to_owned();
    write_local_metadata(root, &metadata).unwrap();
    let snapshot = workspace_dir_path(root, &id);
    fs::create_dir_all(&snapshot).unwrap();
    fs::write(snapshot.join("result.txt"), b"captured bytes").unwrap();
    fs::write(
        workspace_manifest_path(root, &id),
        serde_json::to_vec(&ExpWorkspaceManifest {
            deleted: Vec::new(),
        })
        .unwrap(),
    )
    .unwrap();
    push_experiments_to_remote(
        &primary,
        prefix,
        root,
        &[id],
        false,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    write_remote_metadata_for_test(&replica, prefix, &metadata).await;
    remove_experiment_files(root, &id).unwrap();

    let remote = ExperimentRemote {
        store: replica,
        prefix: prefix.to_owned(),
        primary_fallback: Some(ExperimentPrimaryFallback {
            store: primary,
            prefix: prefix.to_owned(),
        }),
    };
    pull_experiments_from_remote(&remote, root, &[id], false)
        .await
        .unwrap();
    assert_eq!(
        fs::read(workspace_dir_path(root, &id).join("result.txt")).unwrap(),
        b"captured bytes"
    );
}

#[tokio::test]
async fn exp_pull_uses_primary_fallback_after_selected_replica_miss() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_root = tmp.path();
    let primary_inner: std::sync::Arc<dyn object_store::ObjectStore> =
        std::sync::Arc::new(object_store::memory::InMemory::new());
    let replica_inner: std::sync::Arc<dyn object_store::ObjectStore> =
        std::sync::Arc::new(object_store::memory::InMemory::new());
    let primary = Store::new(primary_inner);
    let replica = Store::new(replica_inner);
    let prefix = "team/project";
    let id = ExperimentId::new_v7();
    let meta = ExperimentMetadata {
        schema_version: EXPERIMENT_METADATA_SCHEMA_VERSION,
        exp_id: id,
        base_commit: "b".repeat(40),
        queue_commit: None,
        name: Some("replica-fallback".to_owned()),
        message: None,
        status: "saved".to_owned(),
        param_overrides: BTreeMap::new(),
        stages: BTreeMap::new(),
        metrics: BTreeMap::new(),
        cli_args: vec!["exp".to_owned(), "save".to_owned()],
        host_fingerprint: "test".into(),
        started_at: "2024-01-01T00:00:00.000Z".into(),
        ended_at: None,
    };
    write_local_metadata(repo_root, &meta).unwrap();

    let snapshot_dir = workspace_dir_path(repo_root, &id);
    fs::create_dir_all(&snapshot_dir).unwrap();
    fs::write(snapshot_dir.join("result.txt"), "from primary\n").unwrap();
    let local_manifest = ExpWorkspaceManifest {
        deleted: Vec::new(),
    };
    fs::write(
        workspace_manifest_path(repo_root, &id),
        serde_json::to_vec(&local_manifest).unwrap(),
    )
    .unwrap();

    push_experiments_to_remote(
        &primary,
        prefix,
        repo_root,
        &[id],
        false,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    remove_experiment_files(repo_root, &id).unwrap();

    let remote = ExperimentRemote {
        store: replica,
        prefix: prefix.to_owned(),
        primary_fallback: Some(ExperimentPrimaryFallback {
            store: primary,
            prefix: prefix.to_owned(),
        }),
    };
    let resolved = resolve_remote_experiment_ids_from_remote(
        &remote,
        &[id.to_string()[..12].to_owned()],
        false,
    )
    .await
    .unwrap();
    assert_eq!(resolved, vec![id]);

    let pulled = pull_experiments_from_remote(&remote, repo_root, &[id], false)
        .await
        .unwrap();
    assert_eq!(pulled.pulled, vec![id.to_string()]);
    assert_eq!(read_local_metadata(repo_root, &id).unwrap(), meta);
    assert_eq!(
        fs::read_to_string(workspace_dir_path(repo_root, &id).join("result.txt")).unwrap(),
        "from primary\n"
    );
}

#[test]
fn resolve_experiment_id_rejects_ambiguous_prefix() {
    let tmp = tempfile::tempdir().unwrap();
    let id_a = ExperimentId::new_v7();
    let id_b = ExperimentId::new_v7();
    let make_meta = |id: ExperimentId| ExperimentMetadata {
        schema_version: EXPERIMENT_METADATA_SCHEMA_VERSION,
        exp_id: id,
        base_commit: "0".repeat(40),
        queue_commit: None,
        name: None,
        message: None,
        status: "success".to_owned(),
        param_overrides: BTreeMap::new(),
        stages: BTreeMap::new(),
        metrics: BTreeMap::new(),
        cli_args: Vec::new(),
        host_fingerprint: "test".into(),
        started_at: "2024-01-01T00:00:00.000Z".into(),
        ended_at: None,
    };
    write_local_metadata(tmp.path(), &make_meta(id_a)).unwrap();
    write_local_metadata(tmp.path(), &make_meta(id_b)).unwrap();

    let a = id_a.to_string();
    let b = id_b.to_string();
    let prefix_len = a
        .bytes()
        .zip(b.bytes())
        .take_while(|(left, right)| left == right)
        .count();
    assert!(prefix_len > 0, "UUIDv7 ids should share a timestamp prefix");
    let err = resolve_experiment_id(tmp.path(), &a[..prefix_len]).unwrap_err();
    assert!(matches!(err, CrabError::Configuration { .. }));
}

#[test]
fn summaries_sort_newest_first() {
    let tmp = tempfile::tempdir().unwrap();
    let mut ids = Vec::new();
    for _ in 0..3 {
        let id = ExperimentId::new_v7();
        let meta = ExperimentMetadata {
            schema_version: EXPERIMENT_METADATA_SCHEMA_VERSION,
            exp_id: id,
            base_commit: "0".repeat(40),
            queue_commit: None,
            name: None,
            message: None,
            status: "success".to_owned(),
            param_overrides: BTreeMap::new(),
            stages: BTreeMap::new(),
            metrics: BTreeMap::new(),
            cli_args: Vec::new(),
            host_fingerprint: "test".into(),
            started_at: "2024-01-01T00:00:00.000Z".into(),
            ended_at: None,
        };
        write_local_metadata(tmp.path(), &meta).unwrap();
        ids.push(id);
        std::thread::sleep(std::time::Duration::from_millis(3));
    }
    let summaries = collect_summaries(tmp.path()).unwrap();
    assert_eq!(summaries.len(), 3);
    // Newest first: last-created id is summaries[0].
    assert_eq!(summaries[0].id, ids[2].to_string());
    assert_eq!(summaries[1].id, ids[1].to_string());
    assert_eq!(summaries[2].id, ids[0].to_string());
}

#[test]
fn summaries_absent_dir_is_not_an_error() {
    let tmp = tempfile::tempdir().unwrap();
    let summaries = collect_summaries(tmp.path()).unwrap();
    assert!(summaries.is_empty());
}

/// Under a skewed wall clock, two experiments can end up with
/// a newer UUIDv7 but an older `started_at` (or vice versa).
/// `collect_summaries` must sort by the embedded UUIDv7
/// timestamp so `exp ls` / `exp show` surface experiments in
/// true creation order regardless of the host clock. Inverts
/// the `started_at` field relative to UUID order and asserts
/// the newer UUID still wins.
#[test]
fn summaries_sort_by_uuid_even_when_started_at_disagrees() {
    let tmp = tempfile::tempdir().unwrap();

    // `id_older` is minted first, so its UUIDv7-embedded
    // timestamp is strictly smaller than `id_newer`'s.
    let id_older = ExperimentId::new_v7();
    std::thread::sleep(std::time::Duration::from_millis(5));
    let id_newer = ExperimentId::new_v7();
    assert!(
        id_older.to_string() < id_newer.to_string(),
        "UUIDv7 lex order must follow creation order",
    );

    // Invert the wall-clock timestamps: the older UUID carries
    // a future `started_at`, the newer UUID carries a past
    // one. A sort by `started_at` would rank id_older first;
    // a sort by UUID ranks id_newer first.
    let make = |id: ExperimentId, started_at: &str| ExperimentMetadata {
        schema_version: EXPERIMENT_METADATA_SCHEMA_VERSION,
        exp_id: id,
        base_commit: "0".repeat(40),
        queue_commit: None,
        name: None,
        message: None,
        status: "success".to_owned(),
        param_overrides: BTreeMap::new(),
        stages: BTreeMap::new(),
        metrics: BTreeMap::new(),
        cli_args: Vec::new(),
        host_fingerprint: "test".into(),
        started_at: started_at.to_owned(),
        ended_at: None,
    };

    let meta_older = make(id_older, "2099-12-31T23:59:59.000Z");
    let meta_newer = make(id_newer, "2020-01-01T00:00:00.000Z");
    write_local_metadata(tmp.path(), &meta_older).unwrap();
    write_local_metadata(tmp.path(), &meta_newer).unwrap();

    let summaries = collect_summaries(tmp.path()).unwrap();
    assert_eq!(summaries.len(), 2);
    assert_eq!(
        summaries[0].id,
        id_newer.to_string(),
        "newest UUID must sort first regardless of started_at",
    );
    assert_eq!(summaries[1].id, id_older.to_string());
    // Sanity: the wall-clock timestamps are indeed inverted
    // relative to the UUID order — if a future refactor ever
    // swaps the sort key to `started_at`, this test will
    // start failing with summaries[0].started_at being the
    // 2099 value.
    assert_eq!(summaries[0].started_at, "2020-01-01T00:00:00.000Z");
    assert_eq!(summaries[1].started_at, "2099-12-31T23:59:59.000Z");
}
