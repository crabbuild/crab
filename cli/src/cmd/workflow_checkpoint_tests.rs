use super::*;

#[test]
fn request_mac_is_deterministic_and_token_bound() {
    let payload = serde_json::json!({});
    let first = request_mac("secret", "run", "stage", "nonce", &payload);
    assert_eq!(
        first,
        request_mac("secret", "run", "stage", "nonce", &payload)
    );
    assert_ne!(
        first,
        request_mac("other", "run", "stage", "nonce", &payload)
    );
}

#[test]
fn private_directory_rejects_missing_path() {
    let temp = tempfile::tempdir().expect("tempdir");
    assert!(validate_private_directory(&temp.path().join("missing")).is_err());
}

#[cfg(unix)]
#[test]
fn control_directory_rejects_symlinked_parent() {
    use std::os::unix::fs::symlink;

    let root = tempfile::tempdir().expect("root tempdir");
    let outside = tempfile::tempdir().expect("outside tempdir");
    symlink(outside.path(), root.path().join(".crab")).expect("symlink");
    let error = create_control_directory(root.path(), "exp").expect_err("symlink parent");
    assert!(matches!(
        error,
        CrabError::Configuration { key, .. }
            if key == "workflow_checkpoint_control_dir_symlink"
    ));
}

#[test]
fn snapshot_records_executor_resolved_stage_hash() {
    let execution = tempfile::tempdir().expect("execution tempdir");
    let persistence = tempfile::tempdir().expect("persistence tempdir");
    std::fs::write(
        execution.path().join("crab.yaml"),
        "stages:\n  train:\n    cmd: echo train\n    outs:\n      - path: model.bin\n        checkpoint: true\n",
    )
    .expect("workflow");
    std::fs::write(execution.path().join("model.bin"), b"model").expect("output");
    let expected = format!("b3:{}", "ab".repeat(32));

    snapshot_checkpoint(
        execution.path(),
        persistence.path(),
        "exp",
        "train",
        false,
        Some(&"01".repeat(32)),
        Some(&expected),
    )
    .expect("snapshot");

    let lineage = CheckpointLineage::load(
        &persistence
            .path()
            .join(".crab/workflow/checkpoints/exp/train.json"),
    )
    .expect("lineage");
    assert_eq!(lineage.records[0].stage_hash, expected);
}

#[test]
fn finalization_does_not_duplicate_an_unchanged_checkpoint() {
    let execution = tempfile::tempdir().expect("execution tempdir");
    let persistence = tempfile::tempdir().expect("persistence tempdir");
    std::fs::write(
        execution.path().join("crab.yaml"),
        "stages:\n  train:\n    cmd: echo train\n    outs:\n      - path: model.bin\n        checkpoint: true\n",
    )
    .expect("workflow");
    std::fs::write(execution.path().join("model.bin"), b"model").expect("output");
    let stage_hash = format!("b3:{}", "ab".repeat(32));
    let nonce = "01".repeat(32);

    snapshot_checkpoint(
        execution.path(),
        persistence.path(),
        "exp",
        "train",
        false,
        Some(&nonce),
        Some(&stage_hash),
    )
    .expect("live snapshot");
    snapshot_checkpoint(
        execution.path(),
        persistence.path(),
        "exp",
        "train",
        true,
        None,
        Some(&stage_hash),
    )
    .expect("terminal snapshot");

    let lineage = CheckpointLineage::load(
        &persistence
            .path()
            .join(".crab/workflow/checkpoints/exp/train.json"),
    )
    .expect("lineage");
    assert_eq!(lineage.records.len(), 1);
    assert!(!lineage.records[0].terminal);
}
