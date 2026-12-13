use super::*;
use std::panic::{AssertUnwindSafe, catch_unwind};
use tempfile::TempDir;

/// Build a throwaway git repo at `root` with a single commit
/// containing `crab.yaml`, `params.yaml`, and a canary file.
/// Returns the canary contents for later equality checks.
fn init_repo(root: &Path) -> String {
    run_git(root, &["init", "--initial-branch=main"]);
    run_git(root, &["config", "user.email", "test@example.com"]);
    run_git(root, &["config", "user.name", "Test"]);
    run_git(root, &["config", "commit.gpgsign", "false"]);

    let crab_yaml = r#"
params:
  - params.yaml
stages:
  dummy:
    cmd: "true"
"#;
    fs::write(root.join("crab.yaml"), crab_yaml).unwrap();

    let params_yaml = r#"
model:
  lr: 0.001
  epochs: 10
data:
  window: 30
"#;
    fs::write(root.join("params.yaml"), params_yaml).unwrap();

    let canary = "canary contents".to_owned();
    fs::write(root.join("canary.txt"), &canary).unwrap();

    run_git(root, &["add", "."]);
    run_git(root, &["commit", "-m", "initial"]);
    canary
}

fn run_git(cwd: &Path, args: &[&str]) {
    let output = Command::new("git")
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
fn create_fails_when_tmpdir_already_exists() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    init_repo(root);

    let exp_id = ExperimentId::new_v7();
    let tmpdir = root.join(EXP_WORKTREE_PARENT_REL).join(exp_id.to_string());
    fs::create_dir_all(&tmpdir).unwrap();

    let err = ExperimentWorktree::create(root, exp_id, &BTreeMap::new()).unwrap_err();
    assert!(
        matches!(err, CrabError::ExperimentCollision { .. }),
        "wrong variant: {err}"
    );
}

#[test]
fn create_populates_tmpdir_from_head() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let expected_canary = init_repo(root);

    let exp_id = ExperimentId::new_v7();
    let worktree = ExperimentWorktree::create(root, exp_id, &BTreeMap::new()).unwrap();

    let canary_in_tmp = fs::read_to_string(worktree.path.join("canary.txt")).unwrap();
    assert_eq!(
        canary_in_tmp, expected_canary,
        "canary byte mismatch: tmpdir must mirror HEAD"
    );

    // `base_commit` must look like a full SHA-1.
    assert_eq!(worktree.base_commit.len(), 40);
    assert!(worktree.base_commit.chars().all(|c| c.is_ascii_hexdigit()));
}

#[test]
fn create_ignores_user_index_drift_after_head_capture() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    init_repo(root);

    fs::write(root.join("params.yaml"), "model:\n  lr: 0.9\n").unwrap();
    run_git(root, &["add", "params.yaml"]);

    let exp_id = ExperimentId::new_v7();
    let worktree = ExperimentWorktree::create(root, exp_id, &BTreeMap::new()).unwrap();
    let params_text = fs::read_to_string(worktree.path.join("params.yaml")).unwrap();

    assert!(
        params_text.contains("lr: 0.001"),
        "experiment should materialize committed HEAD, got:\n{params_text}"
    );
}

#[test]
fn create_with_overrides_mutates_params_file() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    init_repo(root);

    let mut overrides = BTreeMap::new();
    overrides.insert("model.lr".to_owned(), "0.005".to_owned());

    let exp_id = ExperimentId::new_v7();
    let worktree = ExperimentWorktree::create(root, exp_id, &overrides).unwrap();

    // Read back through the same parser the stage hasher uses.
    let bytes = fs::read(worktree.path.join("params.yaml")).unwrap();
    let parsed = crate::params::parse(&bytes, Path::new("params.yaml")).unwrap();
    let lr = parsed
        .get("model.lr")
        .expect("model.lr present after override");
    assert_eq!(
        lr.as_f64(),
        Some(0.005),
        "override did not land: parsed value = {lr:?}"
    );

    // Untouched keys stay put.
    let window = parsed.get("data.window").expect("data.window present");
    assert_eq!(window.as_f64(), Some(30.0));
}

#[test]
fn create_with_hydra_style_overrides_adds_updates_and_removes_params() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    init_repo(root);

    let mut overrides = BTreeMap::new();
    overrides.insert("+model.dropout".to_owned(), "0.2".to_owned());
    overrides.insert("++model.lr".to_owned(), "0.004".to_owned());
    overrides.insert("~data.window".to_owned(), String::new());

    let exp_id = ExperimentId::new_v7();
    let worktree = ExperimentWorktree::create(root, exp_id, &overrides).unwrap();

    let bytes = fs::read(worktree.path.join("params.yaml")).unwrap();
    let parsed = crate::params::parse(&bytes, Path::new("params.yaml")).unwrap();
    assert_eq!(
        parsed.get("model.lr").and_then(|scalar| scalar.as_f64()),
        Some(0.004)
    );
    assert_eq!(
        parsed
            .get("model.dropout")
            .and_then(|scalar| scalar.as_f64()),
        Some(0.2)
    );
    assert!(!parsed.contains_key("data.window"));
}

#[test]
fn create_with_file_scoped_overrides_mutates_named_params_file() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    init_repo(root);

    fs::write(
        root.join("crab.yaml"),
        "params:\n  - params.yaml\n  - custom.yaml\nstages:\n  dummy:\n    cmd: \"true\"\n",
    )
    .unwrap();
    fs::write(root.join("custom.yaml"), "model:\n  lr: 0.002\n").unwrap();
    run_git(root, &["add", "crab.yaml", "custom.yaml"]);
    run_git(root, &["commit", "-m", "add custom params"]);

    let mut overrides = BTreeMap::new();
    overrides.insert("custom.yaml:model.lr".to_owned(), "0.009".to_owned());

    let exp_id = ExperimentId::new_v7();
    let worktree = ExperimentWorktree::create(root, exp_id, &overrides).unwrap();

    let params_bytes = fs::read(worktree.path.join("params.yaml")).unwrap();
    let params = crate::params::parse(&params_bytes, Path::new("params.yaml")).unwrap();
    assert_eq!(
        params.get("model.lr").and_then(|scalar| scalar.as_f64()),
        Some(0.001)
    );

    let custom_bytes = fs::read(worktree.path.join("custom.yaml")).unwrap();
    let custom = crate::params::parse(&custom_bytes, Path::new("custom.yaml")).unwrap();
    assert_eq!(
        custom.get("model.lr").and_then(|scalar| scalar.as_f64()),
        Some(0.009)
    );
}

#[test]
fn override_ops_apply_to_json_and_toml_documents() {
    let overrides = BTreeMap::from([
        ("+model.dropout".to_owned(), "0.2".to_owned()),
        ("++model.lr".to_owned(), "0.004".to_owned()),
        ("~data.window".to_owned(), String::new()),
    ]);

    let (json_text, json_consumed) =
        apply_json(r#"{"model":{"lr":0.001},"data":{"window":30}}"#, &overrides).unwrap();
    assert_eq!(json_consumed.len(), 3);
    let json = crate::params::parse(json_text.as_bytes(), Path::new("params.json")).unwrap();
    assert_eq!(
        json.get("model.lr").and_then(|scalar| scalar.as_f64()),
        Some(0.004)
    );
    assert_eq!(
        json.get("model.dropout").and_then(|scalar| scalar.as_f64()),
        Some(0.2)
    );
    assert!(!json.contains_key("data.window"));

    let (toml_text, toml_consumed) =
        apply_toml("model.lr = 0.001\ndata.window = 30\n", &overrides).unwrap();
    assert_eq!(toml_consumed.len(), 3);
    let toml = crate::params::parse(toml_text.as_bytes(), Path::new("params.toml")).unwrap();
    assert_eq!(
        toml.get("model.lr").and_then(|scalar| scalar.as_f64()),
        Some(0.004)
    );
    assert_eq!(
        toml.get("model.dropout").and_then(|scalar| scalar.as_f64()),
        Some(0.2)
    );
    assert!(!toml.contains_key("data.window"));
}

#[test]
fn override_ops_apply_to_python_documents() {
    let overrides = BTreeMap::from([
        ("gamma".to_owned(), "4".to_owned()),
        ("++model.dropout".to_owned(), "0.2".to_owned()),
        ("model.layers.1".to_owned(), "4".to_owned()),
        ("TrainConfig.EPOCHS".to_owned(), "80".to_owned()),
        ("TrainConfig.layers".to_owned(), "12".to_owned()),
        ("~DupConfig.layers".to_owned(), String::new()),
        ("+name".to_owned(), "resnet".to_owned()),
        ("~enabled".to_owned(), String::new()),
    ]);

    let (python_text, consumed) = apply_python(
        "gamma = 3\nenabled = True\nmodel = {\n    \"layers\": [2, 3],\n}\nclass TrainConfig:\n    EPOCHS = 70\n\n    def __init__(self):\n        self.layers = 5\n        self.layers = 9\n\nclass DupConfig:\n    def __init__(self):\n        self.layers = 1\n        self.layers = 2\n",
        &overrides,
    );
    assert_eq!(consumed.len(), 8);

    let parsed = crate::params::parse(python_text.as_bytes(), Path::new("params.py")).unwrap();
    assert_eq!(
        parsed.get("gamma").and_then(|scalar| scalar.as_f64()),
        Some(4.0)
    );
    assert_eq!(
        parsed
            .get("model.dropout")
            .and_then(|scalar| scalar.as_f64()),
        Some(0.2)
    );
    assert_eq!(
        parsed
            .get("model.layers.1")
            .and_then(|scalar| scalar.as_f64()),
        Some(4.0)
    );
    assert_eq!(
        parsed.get("name"),
        Some(&crate::params::Scalar::String("resnet".to_owned()))
    );
    assert_eq!(
        parsed
            .get("TrainConfig.EPOCHS")
            .and_then(|scalar| scalar.as_f64()),
        Some(80.0)
    );
    assert_eq!(
        parsed
            .get("TrainConfig.layers")
            .and_then(|scalar| scalar.as_f64()),
        Some(12.0)
    );
    assert!(!parsed.contains_key("enabled"));
    assert!(!parsed.contains_key("DupConfig.layers"));
}

#[test]
fn create_with_file_scoped_overrides_mutates_python_params_file() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    init_repo(root);

    fs::write(
        root.join("crab.yaml"),
        "params:\n  - params.py\n  - params.yaml\nstages:\n  dummy:\n    cmd: \"true\"\n",
    )
    .unwrap();
    fs::write(
        root.join("params.py"),
        "gamma = 3\nenabled = True\nmodel = {\"lr\": 0.002}\nclass TrainConfig:\n    EPOCHS = 70\n    def __init__(self):\n        self.layers = 5\n        self.layers = 9\n",
    )
    .unwrap();
    run_git(root, &["add", "crab.yaml", "params.py"]);
    run_git(root, &["commit", "-m", "add python params"]);

    let mut overrides = BTreeMap::new();
    overrides.insert("params.py:gamma".to_owned(), "4".to_owned());
    overrides.insert("params.py:++model.dropout".to_owned(), "0.2".to_owned());
    overrides.insert("params.py:TrainConfig.EPOCHS".to_owned(), "80".to_owned());
    overrides.insert("params.py:TrainConfig.layers".to_owned(), "12".to_owned());
    overrides.insert("params.py:~enabled".to_owned(), String::new());

    let exp_id = ExperimentId::new_v7();
    let worktree = ExperimentWorktree::create(root, exp_id, &overrides).unwrap();

    let py_bytes = fs::read(worktree.path.join("params.py")).unwrap();
    let py_params = crate::params::parse(&py_bytes, Path::new("params.py")).unwrap();
    assert_eq!(
        py_params.get("gamma").and_then(|scalar| scalar.as_f64()),
        Some(4.0)
    );
    assert_eq!(
        py_params
            .get("model.dropout")
            .and_then(|scalar| scalar.as_f64()),
        Some(0.2)
    );
    assert_eq!(
        py_params
            .get("TrainConfig.EPOCHS")
            .and_then(|scalar| scalar.as_f64()),
        Some(80.0)
    );
    assert_eq!(
        py_params
            .get("TrainConfig.layers")
            .and_then(|scalar| scalar.as_f64()),
        Some(12.0)
    );
    assert!(!py_params.contains_key("enabled"));
}

#[test]
fn create_rejects_unknown_override_key() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    init_repo(root);

    let mut overrides = BTreeMap::new();
    overrides.insert("nonexistent.key".to_owned(), "1".to_owned());

    let exp_id = ExperimentId::new_v7();
    let err = ExperimentWorktree::create(root, exp_id, &overrides).unwrap_err();
    match err {
        CrabError::Configuration { key, origin } => {
            assert!(key.contains("nonexistent.key"), "message: {key}");
            assert_eq!(origin, "experiment");
        }
        other => panic!("wrong variant: {other}"),
    }

    // The failed create should have cleaned up the partial tmpdir.
    let tmpdir = root.join(EXP_WORKTREE_PARENT_REL).join(exp_id.to_string());
    assert!(
        !tmpdir.exists(),
        "partial tmpdir should have been cleaned up after failure"
    );
}

#[test]
fn cleanup_removes_tmpdir() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    init_repo(root);

    let exp_id = ExperimentId::new_v7();
    let worktree = ExperimentWorktree::create(root, exp_id, &BTreeMap::new()).unwrap();
    let tmpdir = worktree.path.clone();
    assert!(tmpdir.exists());

    worktree.cleanup().unwrap();
    assert!(!tmpdir.exists(), "cleanup must remove tmpdir");
}

#[test]
fn drop_cleans_up_on_unwind() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    init_repo(root);

    let exp_id = ExperimentId::new_v7();
    let tmpdir_path = root.join(EXP_WORKTREE_PARENT_REL).join(exp_id.to_string());

    // Force a panic while holding the worktree. After the unwind
    // the Drop impl must have removed the tmpdir.
    let root_buf = root.to_path_buf();
    let result = catch_unwind(AssertUnwindSafe(move || {
        let _worktree = ExperimentWorktree::create(&root_buf, exp_id, &BTreeMap::new()).unwrap();
        panic!("simulated failure while worktree is live");
    }));
    assert!(result.is_err(), "closure was expected to panic");
    assert!(!tmpdir_path.exists(), "Drop must remove tmpdir on unwind");
}

#[test]
fn sweep_removes_inactive_tmpdirs_and_keeps_active() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();

    let parent = root.join(EXP_WORKTREE_PARENT_REL);
    fs::create_dir_all(&parent).unwrap();

    let active = ExperimentId::new_v7();
    let orphan = ExperimentId::new_v7();

    let active_path = parent.join(active.to_string());
    let orphan_path = parent.join(orphan.to_string());
    fs::create_dir_all(&active_path).unwrap();
    fs::create_dir_all(&orphan_path).unwrap();

    let removed = sweep_orphan_experiment_tmpdirs(root, &[active]).unwrap();
    assert_eq!(removed, 1);
    assert!(active_path.exists(), "active tmpdir must survive");
    assert!(!orphan_path.exists(), "orphan tmpdir must be removed");
}

#[test]
fn sweep_handles_missing_parent_dir() {
    let tmp = TempDir::new().unwrap();
    // Parent dir doesn't exist — sweep returns 0 without error.
    let removed = sweep_orphan_experiment_tmpdirs(tmp.path(), &[]).unwrap();
    assert_eq!(removed, 0);
}

#[test]
fn sweep_skips_non_uuid_directory_entries() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let parent = root.join(EXP_WORKTREE_PARENT_REL);
    fs::create_dir_all(&parent).unwrap();

    let weird = parent.join("not-a-uuid");
    fs::create_dir_all(&weird).unwrap();

    let removed = sweep_orphan_experiment_tmpdirs(root, &[]).unwrap();
    assert_eq!(removed, 0, "non-uuid directories must not be removed");
    assert!(weird.exists());
}
