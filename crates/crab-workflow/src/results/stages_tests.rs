use super::*;
use crate::{CachedCmd, LockedOut, LockedStage, OutKind, StageName};
use crab_types::workflow::StageHash;

fn fixture() -> (tempfile::TempDir, Workflow, Lockfile, Journal, uuid::Uuid) {
    let directory = tempfile::tempdir().unwrap();
    let workflow = crate::yaml::parse("stages:\n  train:\n    cmd: echo training\n").unwrap();
    let mut lockfile = Lockfile::new();
    lockfile.stages.insert(
        StageName::parse("train").unwrap(),
        LockedStage {
            stage_hash: StageHash([1; 32]),
            cmd: CachedCmd::Shell {
                shell: "echo training".into(),
            },
            deps: Vec::new(),
            params: Default::default(),
            env: Default::default(),
            outs: vec![LockedOut {
                path: "model.bin".into(),
                kind: OutKind::File,
                hash: [3; 32],
                size: 17,
                mode: 0o644,
            }],
            metrics: Vec::new(),
            plots: Vec::new(),
            executed_at: "2026-11-18T00:00:00Z".into(),
            duration_ms: 123,
            host_fingerprint: "test".into(),
            attempts: 1,
            source: "Execution".into(),
        },
    );
    let id = uuid::Uuid::now_v7();
    let journal = Journal::open(
        &directory
            .path()
            .join(".crab/workflow/runs")
            .join(id.to_string())
            .join("journal.db"),
    )
    .unwrap();
    journal.insert_run_start(id, "test", "test").unwrap();
    journal.insert_stage_start(id, "train").unwrap();
    admit(&journal, id, 1, [1; 32]);
    (directory, workflow, lockfile, journal, id)
}

fn admit(journal: &Journal, id: uuid::Uuid, attempt: u32, hash: [u8; 32]) {
    for state in [StageState::Resolved, StageState::CacheChecked] {
        journal
            .transition(id, "train", attempt, state, "{}")
            .unwrap();
    }
    journal
        .record_admission(
            id,
            "train",
            attempt,
            &hash,
            [(Some("dataset".into()), hash)].into_iter(),
        )
        .unwrap();
}

#[test]
fn cache_summary_keeps_admitted_identity_without_inheriting_execution_time() {
    let (directory, workflow, lockfile, journal, id) = fixture();
    for state in [
        StageState::Produced,
        StageState::Hashed,
        StageState::Staged,
        StageState::EntryWritten,
        StageState::RefPublished,
        StageState::LockfileUpdated,
        StageState::Committed,
    ] {
        journal
            .transition(id, "train", 1, state, r#"{"source":"Cache"}"#)
            .unwrap();
    }
    let captured = capture_stages(&workflow, directory.path(), &lockfile).unwrap();
    assert_eq!(
        captured,
        vec![StageResult {
            name: "train".into(),
            hash: Some(blake3::Hash::from([1; 32]).to_hex().to_string()),
            state: "Committed".into(),
            duration_ms: None,
            attempts: 1,
            source: "Cache".into(),
            inputs: vec![InputWitness {
                path: Some("dataset".into()),
                hash: blake3::Hash::from([1; 32]).to_hex().to_string(),
            }],
            outputs: vec![OutputWitness {
                path: "model.bin".into(),
                hash: blake3::Hash::from([3; 32]).to_hex().to_string(),
                size: 17,
            }],
        }]
    );
}

#[test]
fn final_failed_attempt_does_not_inherit_success_outputs_or_duration() {
    let (directory, workflow, lockfile, journal, id) = fixture();
    journal
        .transition(id, "train", 1, StageState::Failed, "{}")
        .unwrap();
    journal.insert_stage_retry(id, "train", 2).unwrap();
    admit(&journal, id, 2, [2; 32]);
    journal
        .transition(id, "train", 2, StageState::Failed, "{}")
        .unwrap();
    let captured = capture_stages(&workflow, directory.path(), &lockfile).unwrap();
    let stage = &captured[0];
    assert_eq!(
        (
            stage.attempts,
            stage.state.as_str(),
            stage.duration_ms,
            stage.outputs.len(),
            stage.inputs[0].hash.as_str()
        ),
        (
            2,
            "Failed",
            None,
            0,
            blake3::Hash::from([2; 32]).to_hex().as_str()
        )
    );
}
