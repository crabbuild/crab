use std::collections::BTreeMap;
use std::fs;

use tempfile::TempDir;

use super::*;
use crate::checkpoint::{CHECKPOINT_SCHEMA_VERSION, CheckpointLineage, CheckpointRecord};
use crate::experiment::EXPERIMENT_METADATA_SCHEMA_VERSION;

/// Build a valid [`ExperimentMetadata`] stamped with deterministic
/// stage hashes drawn from `stage_hashes`. Empty `stage_hashes`
/// produces an experiment with no stage entries, which is
/// legitimate — experiments can mint before any stage runs.
fn make_meta(id: ExperimentId, stage_hashes: &[&str]) -> ExperimentMetadata {
    let mut stages = BTreeMap::new();
    for (i, h) in stage_hashes.iter().enumerate() {
        stages.insert(format!("stage-{i}"), (*h).to_owned());
    }
    ExperimentMetadata {
        schema_version: EXPERIMENT_METADATA_SCHEMA_VERSION,
        exp_id: id,
        base_commit: "0".repeat(40),
        queue_commit: None,
        name: None,
        message: None,
        status: "success".to_owned(),
        param_overrides: BTreeMap::new(),
        stages,
        metrics: BTreeMap::new(),
        cli_args: Vec::new(),
        host_fingerprint: "test-host".to_owned(),
        started_at: "2024-01-01T00:00:00.000Z".to_owned(),
        ended_at: None,
    }
}

/// Write `meta` to the conventional path under `repo_root`, creating
/// parents as needed. Mirrors `cmd::exp::write_local_metadata` — if
/// the two ever drift the walker's unit tests will surface the
/// difference immediately.
fn write_meta(repo_root: &Path, meta: &ExperimentMetadata) {
    let dir = repo_root.join(EXP_META_PARENT_REL);
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join(format!("{}{EXP_META_SUFFIX}", meta.exp_id));
    let bytes = meta.canonical_json().expect("serialize ok");
    fs::write(&file, bytes).unwrap();
}

#[test]
fn collect_local_workflow_live_set_unions_stages_and_ids() {
    let tmp = TempDir::new().unwrap();
    let id_a = ExperimentId::new_v7();
    std::thread::sleep(std::time::Duration::from_millis(2));
    let id_b = ExperimentId::new_v7();

    write_meta(tmp.path(), &make_meta(id_a, &["aa", "bb"]));
    write_meta(tmp.path(), &make_meta(id_b, &["bb", "cc"]));

    let live = collect_local_workflow_live_set(tmp.path()).expect("walk ok");
    assert_eq!(live.experiment_ids.len(), 2);
    assert!(live.experiment_ids.contains(&id_a));
    assert!(live.experiment_ids.contains(&id_b));
    // Union across both experiments: "aa", "bb", "cc".
    assert_eq!(live.stage_hashes.len(), 3);
    assert!(live.stage_hashes.contains("aa"));
    assert!(live.stage_hashes.contains("bb"));
    assert!(live.stage_hashes.contains("cc"));
    assert!(!live.is_empty());
}

#[test]
fn collect_local_workflow_live_set_missing_parent_dir_is_empty() {
    let tmp = TempDir::new().unwrap();
    let live = collect_local_workflow_live_set(tmp.path()).expect("walk ok");
    assert!(live.is_empty());
    assert_eq!(live, LocalWorkflowLiveSet::default());
}

#[test]
fn collect_local_workflow_live_set_rejects_malformed_metadata() {
    let tmp = TempDir::new().unwrap();
    let valid_id = ExperimentId::new_v7();
    write_meta(tmp.path(), &make_meta(valid_id, &["aa"]));
    let corrupt_id = ExperimentId::new_v7();
    let path = tmp
        .path()
        .join(EXP_META_PARENT_REL)
        .join(format!("{corrupt_id}.meta.json"));
    fs::write(path, b"{ invalid json").unwrap();
    let result = collect_local_workflow_live_set(tmp.path());
    assert!(matches!(
        result,
        Err(CrabError::ExperimentMetadataMalformed { .. })
    ));
}

#[test]
fn collect_local_workflow_live_set_ignores_non_meta_files() {
    let tmp = TempDir::new().unwrap();
    let valid_id = ExperimentId::new_v7();
    write_meta(tmp.path(), &make_meta(valid_id, &["aa"]));

    let dir = tmp.path().join(EXP_META_PARENT_REL);
    fs::write(dir.join("README.md"), "hello").unwrap();
    // Subdirectory resembling an experiment tmpdir — must be
    // skipped without trying to read it as a meta blob.
    fs::create_dir_all(dir.join(format!("{valid_id}"))).unwrap();

    let live = collect_local_workflow_live_set(tmp.path()).expect("walk ok");
    assert_eq!(live.experiment_ids.len(), 1);
    assert_eq!(live.stage_hashes.len(), 1);
}

#[test]
fn collect_local_workflow_live_set_handles_experiment_without_stages() {
    // An experiment that failed before any stage was hashed
    // writes a meta blob with an empty `stages` map. The
    // experiment id should still count as live — the user may
    // want to re-inspect it — but no stage hash contributes.
    let tmp = TempDir::new().unwrap();
    let id = ExperimentId::new_v7();
    write_meta(tmp.path(), &make_meta(id, &[]));

    let live = collect_local_workflow_live_set(tmp.path()).expect("walk ok");
    assert!(live.experiment_ids.contains(&id));
    assert!(live.stage_hashes.is_empty());
}

#[test]
fn collect_local_workflow_live_set_keeps_checkpoint_payloads_live() {
    let tmp = TempDir::new().unwrap();
    let id = ExperimentId::new_v7();
    let payload_hash = format!("b3:{}", "ab".repeat(32));
    let state_root = tmp.path().join(CHECKPOINT_PARENT_REL).join(id.to_string());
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
            request_nonce: None,
            stage_hash: format!("b3:{}", "cd".repeat(32)),
            created_at_unix_ms: 0,
            outputs: BTreeMap::from([("model.bin".to_owned(), payload_hash.clone())]),
            metrics: BTreeMap::new(),
            terminal: false,
            resumable: true,
        })
        .unwrap();
    lineage.save_atomic(&state_root.join("train.json")).unwrap();

    let live = collect_local_workflow_live_set(tmp.path()).unwrap();
    assert!(live.experiment_ids.contains(&id));
    assert!(live.stage_hashes.contains(&"cd".repeat(32)));
    assert!(live.checkpoint_object_hashes.contains(&payload_hash));
}

#[test]
fn collect_local_workflow_live_set_fails_closed_on_missing_checkpoint_payload() {
    let tmp = TempDir::new().unwrap();
    let id = ExperimentId::new_v7();
    let state_root = tmp.path().join(CHECKPOINT_PARENT_REL).join(id.to_string());
    fs::create_dir_all(&state_root).unwrap();
    let mut lineage = CheckpointLineage::default();
    lineage
        .append(CheckpointRecord {
            schema_version: CHECKPOINT_SCHEMA_VERSION,
            id: "checkpoint-0".to_owned(),
            experiment: id.to_string(),
            stage: "train".to_owned(),
            sequence: 0,
            parent: None,
            request_nonce: None,
            stage_hash: format!("b3:{}", "cd".repeat(32)),
            created_at_unix_ms: 0,
            outputs: BTreeMap::from([("model.bin".to_owned(), format!("b3:{}", "ab".repeat(32)))]),
            metrics: BTreeMap::new(),
            terminal: false,
            resumable: true,
        })
        .unwrap();
    lineage.save_atomic(&state_root.join("train.json")).unwrap();

    let error = collect_local_workflow_live_set(tmp.path()).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("checkpoint payload is unavailable")
    );
}
