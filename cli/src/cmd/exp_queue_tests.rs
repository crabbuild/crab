use super::*;
use tempfile::TempDir;

fn queue_entry(id: &str, status: ExpStatus) -> ExpQueueEntry {
    ExpQueueEntry {
        id: id.to_owned(),
        queued_at: "2026-05-05T12:00:00Z".to_owned(),
        base_commit: "abc123".to_owned(),
        name: None,
        message: None,
        param_overrides: std::collections::BTreeMap::new(),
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

fn init_repo(root: &Path) {
    run_git(root, &["init", "--initial-branch=main"]);
    run_git(root, &["config", "user.email", "test@example.com"]);
    run_git(root, &["config", "user.name", "Test"]);
    run_git(root, &["config", "commit.gpgsign", "false"]);
    std::fs::write(root.join("README.md"), "test\n").unwrap();
    run_git(root, &["add", "README.md"]);
    run_git(root, &["commit", "-m", "initial"]);
}

fn init_workflow_repo(root: &Path) {
    run_git(root, &["init", "--initial-branch=main"]);
    run_git(root, &["config", "user.email", "test@example.com"]);
    run_git(root, &["config", "user.name", "Test"]);
    run_git(root, &["config", "commit.gpgsign", "false"]);

    std::fs::create_dir_all(root.join(".crab")).unwrap();
    std::fs::write(
        root.join(".crab/local.toml"),
        "[workflow]\nenabled = true\n",
    )
    .unwrap();
    std::fs::write(root.join("params.yaml"), "model:\n  lr: 0.001\n").unwrap();
    std::fs::write(
        root.join("crab.yaml"),
        concat!(
            "params:\n",
            "  - params.yaml\n",
            "stages:\n",
            "  copy:\n",
            "    cmd: \"cp params.yaml out.txt\"\n",
            "    deps:\n",
            "      - params.yaml\n",
            "    outs:\n",
            "      - out.txt\n",
            "    params:\n",
            "      - model.lr\n",
        ),
    )
    .unwrap();
    run_git(root, &["add", "-A"]);
    run_git(root, &["commit", "-m", "initial workflow"]);
}

fn init_copy_paths_workflow_repo(root: &Path) {
    run_git(root, &["init", "--initial-branch=main"]);
    run_git(root, &["config", "user.email", "test@example.com"]);
    run_git(root, &["config", "user.name", "Test"]);
    run_git(root, &["config", "commit.gpgsign", "false"]);

    std::fs::create_dir_all(root.join(".crab")).unwrap();
    std::fs::write(
        root.join(".crab/local.toml"),
        "[workflow]\nenabled = true\n",
    )
    .unwrap();
    std::fs::write(
        root.join("crab.yaml"),
        concat!(
            "stages:\n",
            "  use_secret:\n",
            "    cmd: \"cp secret.txt out.txt\"\n",
            "    deps:\n",
            "      - secret.txt\n",
            "    outs:\n",
            "      - out.txt\n",
        ),
    )
    .unwrap();
    run_git(root, &["add", ".crab/local.toml", "crab.yaml"]);
    run_git(root, &["commit", "-m", "initial workflow"]);
    std::fs::write(root.join("secret.txt"), "queued\n").unwrap();
}

fn run_git(cwd: &Path, args: &[&str]) {
    let output = StdCommand::new("git")
        .args(args)
        .current_dir(cwd)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn queue_accepts_remove_override_without_equals() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    init_repo(root);

    let args = QueueArgs {
        set_param: vec!["~model.dropout".to_owned()],
        copy_paths: Vec::new(),
        message: None,
        json: true,
    };

    run_exp_queue(&args, root).unwrap();

    let queue = ExpQueue::new(root.join(".crab/exp-queue"));
    let entries = queue.list_all().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(
        entries[0]
            .param_overrides
            .get("~model.dropout")
            .map(String::as_str),
        Some("")
    );
}

#[test]
fn queue_args_accept_set_short_and_alias() {
    let args = QueueArgs::try_parse_from([
        "queue",
        "-S",
        "model.lr=0.01",
        "--set",
        "model.depth=4",
        "-C",
        "secrets.env",
        "-m",
        "queued message",
    ])
    .unwrap();

    assert_eq!(args.set_param, vec!["model.lr=0.01", "model.depth=4"]);
    assert_eq!(args.copy_paths, vec![PathBuf::from("secrets.env")]);
    assert_eq!(args.message.as_deref(), Some("queued message"));
}

#[test]
fn queue_from_exp_run_allows_empty_overrides_and_persists_name() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    init_repo(root);

    let payload = queue_experiments(
        root,
        &[],
        Some("manual-snapshot".to_owned()),
        Some("manual message".to_owned()),
        vec!["train".to_owned()],
        QueueTargetFlags {
            recursive: true,
            single_item: true,
            force_downstream: true,
            ..QueueTargetFlags::default()
        },
        vec![PathBuf::from("secrets.env")],
        true,
        "exp run --queue",
    )
    .unwrap();
    assert_eq!(payload.queued_count, 1);

    let queue = ExpQueue::new(root.join(".crab/exp-queue"));
    let entries = queue.list_all().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name.as_deref(), Some("manual-snapshot"));
    assert_eq!(entries[0].message.as_deref(), Some("manual message"));
    assert!(entries[0].param_overrides.is_empty());
    assert_eq!(entries[0].targets, vec!["train".to_owned()]);
    assert!(entries[0].recursive);
    assert!(entries[0].single_item);
    assert!(entries[0].force_downstream);
    assert_eq!(entries[0].copy_paths, vec![PathBuf::from("secrets.env")]);
}

#[test]
fn queue_from_exp_run_suffixes_names_for_sweeps() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    init_repo(root);

    let payload = queue_experiments(
        root,
        &["model.lr=0.001,0.002".to_owned()],
        Some("sweep".to_owned()),
        None,
        Vec::new(),
        QueueTargetFlags::default(),
        Vec::new(),
        true,
        "exp run --queue",
    )
    .unwrap();
    assert_eq!(payload.queued_count, 2);

    let queue = ExpQueue::new(root.join(".crab/exp-queue"));
    let mut names = queue
        .list_all()
        .unwrap()
        .into_iter()
        .map(|entry| entry.name.unwrap())
        .collect::<Vec<_>>();
    names.sort();
    assert_eq!(names, vec!["sweep-1", "sweep-2"]);
}

#[test]
fn queue_expands_hydra_choice_and_stop_exclusive_range() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    init_repo(root);

    let payload = queue_experiments(
        root,
        &[
            "model.arch=choice(resnet,efficientnet)".to_owned(),
            "model.lr=range(1,4)".to_owned(),
        ],
        None,
        None,
        Vec::new(),
        QueueTargetFlags::default(),
        Vec::new(),
        true,
        "exp run --queue",
    )
    .unwrap();
    assert_eq!(payload.queued_count, 6);

    let queue = ExpQueue::new(root.join(".crab/exp-queue"));
    let entries = queue.list_all().unwrap();
    assert_eq!(entries.len(), 6);
    assert_eq!(entries[0].param_overrides["model.arch"], "resnet");
    assert_eq!(entries[0].param_overrides["model.lr"], "1");
    assert_eq!(entries[5].param_overrides["model.arch"], "efficientnet");
    assert_eq!(entries[5].param_overrides["model.lr"], "3");
}

#[test]
fn queue_remove_all_keeps_running_tasks() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let queue = ExpQueue::new(root.join(".crab/exp-queue"));
    queue
        .enqueue(&queue_entry("running-task", ExpStatus::Running))
        .unwrap();
    queue
        .enqueue(&queue_entry("done-task", ExpStatus::Done))
        .unwrap();
    queue
        .enqueue(&queue_entry("failed-task", ExpStatus::Failed))
        .unwrap();
    queue
        .enqueue(&queue_entry("pending-task", ExpStatus::Pending))
        .unwrap();
    std::fs::create_dir_all(root.join(".crab/exp-queue/logs")).unwrap();
    std::fs::write(queue_log_path(root, "running-task"), "running\n").unwrap();
    std::fs::write(queue_log_path(root, "done-task"), "done\n").unwrap();
    std::fs::write(queue_log_path(root, "failed-task"), "failed\n").unwrap();
    std::fs::write(queue_log_path(root, "pending-task"), "pending\n").unwrap();

    let payload = run_exp_queue_remove(
        &QueueRemoveArgs {
            ids: Vec::new(),
            all: true,
            queued: false,
            success: false,
            failed: false,
            json: false,
        },
        root,
    )
    .unwrap();

    assert_eq!(
        payload.removed,
        vec!["done-task", "failed-task", "pending-task"]
    );
    assert_eq!(payload.skipped_running, vec!["running-task"]);

    let remaining = queue.list_all().unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].id, "running-task");
    assert!(queue_log_path(root, "running-task").exists());
    assert!(!queue_log_path(root, "done-task").exists());
    assert!(!queue_log_path(root, "failed-task").exists());
    assert!(!queue_log_path(root, "pending-task").exists());
}

#[test]
fn queue_remove_rejects_running_task_by_id() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let queue = ExpQueue::new(root.join(".crab/exp-queue"));
    queue
        .enqueue(&queue_entry("running-task", ExpStatus::Running))
        .unwrap();

    let err = run_exp_queue_remove(
        &QueueRemoveArgs {
            ids: vec!["running-task".to_owned()],
            all: false,
            queued: false,
            success: false,
            failed: false,
            json: false,
        },
        root,
    )
    .unwrap_err();
    assert!(matches!(err, CrabError::Configuration { .. }));
}

#[test]
fn queue_logs_read_persisted_stage_output() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let worktree = TempDir::new().unwrap();
    let run_dir = worktree.path().join(".crab/workflow/runs/run-1");
    std::fs::create_dir_all(&run_dir).unwrap();
    std::fs::write(run_dir.join("stage-copy.log"), "copy output\n").unwrap();
    std::fs::write(run_dir.join("stage-train.log"), "train output\n").unwrap();

    persist_queue_logs(root, "done-task", worktree.path(), "success").unwrap();
    let queue = ExpQueue::new(root.join(".crab/exp-queue"));
    queue
        .enqueue(&queue_entry("done-task", ExpStatus::Done))
        .unwrap();

    let payload = run_exp_queue_logs(
        &QueueLogsArgs {
            id: "done".to_owned(),
            encoding: Some("utf-8".to_owned()),
            follow: false,
            json: true,
        },
        root,
    )
    .unwrap();

    assert_eq!(payload.id, "done-task");
    assert!(payload.contents.contains("copy output"));
    assert!(payload.contents.contains("train output"));
}

#[test]
fn queue_kill_force_writes_requests_for_all_running_tasks() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let queue = ExpQueue::new(root.join(".crab/exp-queue"));
    queue
        .enqueue(&queue_entry("running-a", ExpStatus::Running))
        .unwrap();
    queue
        .enqueue(&queue_entry("running-b", ExpStatus::Running))
        .unwrap();
    queue
        .enqueue(&queue_entry("pending-task", ExpStatus::Pending))
        .unwrap();

    let payload = run_exp_queue_kill(
        &QueueKillArgs {
            ids: Vec::new(),
            force: true,
            json: false,
        },
        root,
    )
    .unwrap();

    assert_eq!(payload.killed, vec!["running-a", "running-b"]);
    assert_eq!(
        std::fs::read_to_string(queue_kill_path(root, "running-a")).unwrap(),
        "force\n"
    );
    assert!(!queue_kill_path(root, "pending-task").exists());
}

#[test]
fn queue_kill_target_writes_graceful_request() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let queue = ExpQueue::new(root.join(".crab/exp-queue"));
    queue
        .enqueue(&queue_entry("running-task", ExpStatus::Running))
        .unwrap();

    let payload = run_exp_queue_kill(
        &QueueKillArgs {
            ids: vec!["running-task".to_owned()],
            force: false,
            json: false,
        },
        root,
    )
    .unwrap();

    assert_eq!(payload.killed, vec!["running-task"]);
    assert_eq!(
        std::fs::read_to_string(queue_kill_path(root, "running-task")).unwrap(),
        "graceful\n"
    );
}

#[test]
fn queue_stop_kill_writes_stop_and_kill_requests() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let queue = ExpQueue::new(root.join(".crab/exp-queue"));
    queue
        .enqueue(&queue_entry("running-task", ExpStatus::Running))
        .unwrap();

    run_exp_stop(
        &StopArgs {
            kill: true,
            json: false,
        },
        root,
    )
    .unwrap();

    assert!(root.join(".crab/exp-queue/.stop").exists());
    assert_eq!(
        std::fs::read_to_string(queue_kill_path(root, "running-task")).unwrap(),
        "force\n"
    );
}

#[test]
fn start_clears_stop_signal_without_active_worker() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let queue = ExpQueue::new(root.join(".crab/exp-queue"));
    queue
        .enqueue(&queue_entry("pending-task", ExpStatus::Pending))
        .unwrap();
    std::fs::write(queue_stop_path(root), b"stop").unwrap();

    clear_stale_stop_signal(root, &queue, &queue_stop_path(root)).unwrap();

    assert!(!queue_stop_path(root).exists());
}

#[test]
fn start_preserves_stop_signal_for_active_worker() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let worktree = TempDir::new().unwrap();
    let queue = ExpQueue::new(root.join(".crab/exp-queue"));
    queue
        .enqueue(&queue_entry("running-task", ExpStatus::Running))
        .unwrap();
    std::fs::write(queue_stop_path(root), b"stop").unwrap();
    let _guard = mark_queue_run_active(
        root,
        "running-task",
        worktree.path(),
        "2026-05-05T12:00:00Z",
    )
    .unwrap();
    mark_queue_child_started(root, "running-task", 42).unwrap();

    clear_stale_stop_signal(root, &queue, &queue_stop_path(root)).unwrap();

    assert!(queue_stop_path(root).exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn start_writes_metadata_for_queued_experiment_id_at_queued_commit() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    init_workflow_repo(root);

    let base_commit = resolve_head(root).unwrap();
    run_exp_queue(
        &QueueArgs {
            set_param: vec!["model.lr=0.002".to_owned()],
            copy_paths: Vec::new(),
            message: None,
            json: true,
        },
        root,
    )
    .unwrap();
    std::fs::write(root.join("params.yaml"), "model:\n  lr: 0.9\n").unwrap();
    run_git(root, &["add", "params.yaml"]);
    run_git(root, &["commit", "-m", "move head after queue"]);

    run_exp_start(
        &StartArgs {
            jobs: 1,
            json: true,
        },
        root,
    )
    .await
    .unwrap();

    let queue = ExpQueue::new(root.join(".crab/exp-queue"));
    let entries = queue.list_all().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].status, ExpStatus::Done);

    let meta_path = root
        .join(".crab/workflow/exp")
        .join(format!("{}.meta.json", entries[0].id));
    let meta: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&meta_path).unwrap()).unwrap();
    assert_eq!(meta["exp_id"], entries[0].id);
    assert_eq!(meta["base_commit"], base_commit);
    assert_eq!(meta["queue_commit"], base_commit);
    assert_eq!(meta["param_overrides"]["model.lr"], "0.002");
}

#[tokio::test(flavor = "multi_thread")]
async fn start_replays_copy_paths_for_queued_experiment() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    init_copy_paths_workflow_repo(root);

    queue_from_exp_run(
        root,
        &[],
        None,
        None,
        Vec::new(),
        QueueTargetFlags::default(),
        vec![PathBuf::from("secret.txt")],
        OutputMode::Text,
    )
    .unwrap();

    run_exp_start(
        &StartArgs {
            jobs: 1,
            json: false,
        },
        root,
    )
    .await
    .unwrap();

    let entries = ExpQueue::new(root.join(".crab/exp-queue"))
        .list_all()
        .unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].status, ExpStatus::Done);
}
