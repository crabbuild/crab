//! Round-trip every workflow payload schema through `serde_json`
//! and assert the field shapes the CLI and downstream consumers
//! depend on. Paths are serialized as plain strings, hashes are
//! lowercase 64-char hex (with an optional `b3:` prefix that the
//! payload treats as opaque), and every schema constant has its
//! matching stable name.

use super::*;

/// 64-char lowercase hex fixture representing a blake3 stage hash.
const HASH_HEX: &str = "0000000000000000000000000000000000000000000000000000000000000000";

#[test]
fn schema_constants_are_stable() {
    // Stable schema names — consumers key on these strings.
    assert_eq!(WORKFLOW_SCHEMA_VERSION, "1.0");
    assert_eq!(WORKFLOW_STAGE_RESULT_SCHEMA, "workflow.stage_result");
    assert_eq!(WORKFLOW_RUN_SCHEMA, "workflow.run");
    assert_eq!(WORKFLOW_STAGE_STARTED_SCHEMA, "workflow.stage.started");
    assert_eq!(
        WORKFLOW_STAGE_CACHE_CHECKED_SCHEMA,
        "workflow.stage.cache_checked"
    );
    assert_eq!(WORKFLOW_STAGE_RUNNING_SCHEMA, "workflow.stage.running");
    assert_eq!(WORKFLOW_STAGE_PRODUCED_SCHEMA, "workflow.stage.produced");
    assert_eq!(WORKFLOW_STAGE_HASHED_SCHEMA, "workflow.stage.hashed");
    assert_eq!(WORKFLOW_STAGE_COMMITTED_SCHEMA, "workflow.stage.committed");
    assert_eq!(WORKFLOW_STAGE_FAILED_SCHEMA, "workflow.stage.failed");
    assert_eq!(
        WORKFLOW_STAGE_NOT_STARTED_SCHEMA,
        "workflow.stage.not_started"
    );
}

#[test]
fn stage_result_serializes_expected_fields() {
    let payload = WorkflowStageResult {
        stage_name: "train".to_owned(),
        stage_hash: HASH_HEX.to_owned(),
        cache_hit: true,
        duration_ms: 1234,
        outs: vec![WorkflowStageOut {
            path: PathBuf::from("out/model.pkl"),
            file_hash: "b3:aa".to_owned(),
            size: 42,
        }],
        attempts: 2,
        side_effects_skipped: false,
        source: Some("Local".to_owned()),
    };
    let v = serde_json::to_value(&payload).unwrap();
    assert_eq!(v["stage_name"], "train");
    assert_eq!(v["stage_hash"], HASH_HEX);
    assert_eq!(v["cache_hit"], true);
    assert_eq!(v["duration_ms"], 1234);
    assert_eq!(v["attempts"], 2);
    assert_eq!(v["outs"][0]["path"], "out/model.pkl");
    assert_eq!(v["outs"][0]["file_hash"], "b3:aa");
    assert_eq!(v["outs"][0]["size"], 42);
    // side_effects_skipped is false, so it should be omitted
    assert!(v.get("side_effects_skipped").is_none());
}

#[test]
fn stage_started_round_trips() {
    let payload = WorkflowStageStarted {
        stage: "train".to_owned(),
        stage_hash: HASH_HEX.to_owned(),
        attempt: 1,
        elapsed_ms: None,
    };
    let v = serde_json::to_value(&payload).unwrap();
    assert_eq!(v["stage"], "train");
    assert_eq!(v["stage_hash"], HASH_HEX);
    assert_eq!(v["attempt"], 1);
}

#[test]
fn stage_cache_checked_encodes_hit_source() {
    let hit = WorkflowStageCacheChecked {
        stage: "train".to_owned(),
        stage_hash: HASH_HEX.to_owned(),
        hit: true,
        hit_source: "local".to_owned(),
        elapsed_ms: None,
    };
    let v = serde_json::to_value(&hit).unwrap();
    assert_eq!(v["hit"], true);
    assert_eq!(v["hit_source"], "local");

    // Miss-path shape: `hit: false`, `hit_source: "none"`.
    let miss = WorkflowStageCacheChecked {
        stage: "train".to_owned(),
        stage_hash: HASH_HEX.to_owned(),
        hit: false,
        hit_source: "none".to_owned(),
        elapsed_ms: None,
    };
    let v = serde_json::to_value(&miss).unwrap();
    assert_eq!(v["hit"], false);
    assert_eq!(v["hit_source"], "none");
}

#[test]
fn stage_running_carries_pid_and_started_at() {
    let payload = WorkflowStageRunning {
        stage: "train".to_owned(),
        stage_hash: HASH_HEX.to_owned(),
        pid: 42,
        attempt: 3,
        started_at: "2026-01-01T00:00:00.000Z".to_owned(),
    };
    let v = serde_json::to_value(&payload).unwrap();
    assert_eq!(v["pid"], 42);
    assert_eq!(v["attempt"], 3);
    assert_eq!(v["started_at"], "2026-01-01T00:00:00.000Z");
}

#[test]
fn stage_produced_exit_code_is_always_zero() {
    // The schema models `Produced` as clean-exit only — the
    // `exit_code` field documents that invariant.
    let payload = WorkflowStageProduced {
        stage: "train".to_owned(),
        stage_hash: HASH_HEX.to_owned(),
        exit_code: 0,
        elapsed_ms: None,
    };
    let v = serde_json::to_value(&payload).unwrap();
    assert_eq!(v["exit_code"], 0);
}

#[test]
fn stage_hashed_enumerates_outs() {
    let payload = WorkflowStageHashed {
        stage: "train".to_owned(),
        stage_hash: HASH_HEX.to_owned(),
        outs: vec![
            WorkflowStageOut {
                path: PathBuf::from("a.txt"),
                file_hash: "b3:aa".to_owned(),
                size: 1,
            },
            WorkflowStageOut {
                path: PathBuf::from("b.txt"),
                file_hash: "b3:bb".to_owned(),
                size: 2,
            },
        ],
        elapsed_ms: None,
    };
    let v = serde_json::to_value(&payload).unwrap();
    assert_eq!(v["outs"].as_array().unwrap().len(), 2);
    assert_eq!(v["outs"][0]["path"], "a.txt");
    assert_eq!(v["outs"][1]["file_hash"], "b3:bb");
}

#[test]
fn stage_committed_echoes_duration_attempts_cache_hit() {
    let payload = WorkflowStageCommitted {
        stage: "train".to_owned(),
        stage_hash: HASH_HEX.to_owned(),
        duration_ms: 999,
        attempts: 2,
        cache_hit: false,
        elapsed_ms: None,
    };
    let v = serde_json::to_value(&payload).unwrap();
    assert_eq!(v["duration_ms"], 999);
    assert_eq!(v["attempts"], 2);
    assert_eq!(v["cache_hit"], false);
}

#[test]
fn stage_failed_skips_none_optional_fields() {
    // `None` fields drop out of the JSON so consumers can
    // distinguish "not applicable" from "zero".
    let timed_out = WorkflowStageFailed {
        stage: "train".to_owned(),
        stage_hash: HASH_HEX.to_owned(),
        reason: "timeout".to_owned(),
        exit_code: None,
        signal: None,
        timed_out: true,
        stderr_tail: None,
        elapsed_ms: None,
    };
    let v = serde_json::to_value(&timed_out).unwrap();
    assert_eq!(v["reason"], "timeout");
    assert_eq!(v["timed_out"], true);
    assert!(v.get("exit_code").is_none());
    assert!(v.get("signal").is_none());
    assert!(v.get("stderr_tail").is_none());

    // Populated-exit-code case: exit_nonzero carries the real
    // code while signal/timed_out stay at their defaults.
    let bad_exit = WorkflowStageFailed {
        stage: "train".to_owned(),
        stage_hash: HASH_HEX.to_owned(),
        reason: "exit_nonzero".to_owned(),
        exit_code: Some(77),
        signal: None,
        timed_out: false,
        stderr_tail: Some("last 2KB of stderr".to_owned()),
        elapsed_ms: None,
    };
    let v = serde_json::to_value(&bad_exit).unwrap();
    assert_eq!(v["exit_code"], 77);
    assert_eq!(v["timed_out"], false);
    assert_eq!(v["stderr_tail"], "last 2KB of stderr");
}

#[test]
fn stage_not_started_encodes_reason() {
    // The `reason` vocabulary is stable — `"prior_stage_failed"`
    // and `"upstream_failed"` are the two values the scheduler
    // emits today. New reasons must be added here before the
    // scheduler can use them.
    let payload = WorkflowStageNotStarted {
        stage: "report".to_owned(),
        reason: "upstream_failed".to_owned(),
    };
    let v = serde_json::to_value(&payload).unwrap();
    assert_eq!(v["stage"], "report");
    assert_eq!(v["reason"], "upstream_failed");
}

#[test]
fn run_summary_enumerates_bins_and_stage_records() {
    let payload = WorkflowRunSummary {
        succeeded: vec!["clean".to_owned(), "train".to_owned()],
        failed: vec!["report".to_owned()],
        not_started: Vec::new(),
        stages: vec![WorkflowStageResult {
            stage_name: "clean".to_owned(),
            stage_hash: HASH_HEX.to_owned(),
            cache_hit: false,
            duration_ms: 120,
            outs: vec![WorkflowStageOut {
                path: PathBuf::from("clean.csv"),
                file_hash: "b3:aa".to_owned(),
                size: 100,
            }],
            attempts: 1,
            side_effects_skipped: false,
            source: Some("Execution".to_owned()),
        }],
        duration_ms: 999,
    };
    let v = serde_json::to_value(&payload).unwrap();

    // Bins surface as arrays of stage-name strings.
    let succeeded: Vec<&str> = v["succeeded"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap())
        .collect();
    assert_eq!(succeeded, vec!["clean", "train"]);
    let failed: Vec<&str> = v["failed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap())
        .collect();
    assert_eq!(failed, vec!["report"]);
    assert!(v["not_started"].as_array().unwrap().is_empty());

    // Per-stage records keep the `WorkflowStageResult` shape.
    assert_eq!(v["stages"][0]["stage_name"], "clean");
    assert_eq!(v["stages"][0]["cache_hit"], false);
    assert_eq!(v["stages"][0]["outs"][0]["path"], "clean.csv");
    assert_eq!(v["duration_ms"], 999);
}

// ── Tier restore event payload tests ────────────────────────────

#[test]
fn tier_event_schema_constants_are_stable() {
    assert_eq!(TIER_EVENT_SCHEMA, "tier.event");
    assert_eq!(TIER_EVENT_VERSION, "1.0");
}

#[test]
fn restore_submit_serializes_expected_fields() {
    let payload = RestoreSubmitPayload {
        xorb_hash: "abc123".to_owned(),
        class: "S3 Glacier Flexible Retrieval".to_owned(),
        restore_tier: "standard".to_owned(),
        requested_at: "2026-01-01T00:00:00.000Z".to_owned(),
        expected_ready_at: Some("2026-01-01T06:00:00.000Z".to_owned()),
        poll_interval_ms: 30_000,
    };
    let v = serde_json::to_value(&payload).unwrap();
    assert_eq!(v["xorb_hash"], "abc123");
    assert_eq!(v["class"], "S3 Glacier Flexible Retrieval");
    assert_eq!(v["restore_tier"], "standard");
    assert_eq!(v["requested_at"], "2026-01-01T00:00:00.000Z");
    assert_eq!(v["expected_ready_at"], "2026-01-01T06:00:00.000Z");
    assert_eq!(v["poll_interval_ms"], 30_000);
}

#[test]
fn restore_submit_skips_none_expected_ready_at() {
    let payload = RestoreSubmitPayload {
        xorb_hash: "def456".to_owned(),
        class: "Azure Archive".to_owned(),
        restore_tier: "high".to_owned(),
        requested_at: "2026-01-01T00:00:00.000Z".to_owned(),
        expected_ready_at: None,
        poll_interval_ms: 30_000,
    };
    let v = serde_json::to_value(&payload).unwrap();
    assert!(v.get("expected_ready_at").is_none());
}

#[test]
fn restore_complete_serializes_expected_fields() {
    let payload = RestoreCompletePayload {
        xorb_hash: "abc123".to_owned(),
        class: "S3 Glacier Deep Archive".to_owned(),
        state: "ready".to_owned(),
        completed_at: "2026-01-01T12:00:00.000Z".to_owned(),
        wait_ms: 43_200_000,
    };
    let v = serde_json::to_value(&payload).unwrap();
    assert_eq!(v["xorb_hash"], "abc123");
    assert_eq!(v["class"], "S3 Glacier Deep Archive");
    assert_eq!(v["state"], "ready");
    assert_eq!(v["completed_at"], "2026-01-01T12:00:00.000Z");
    assert_eq!(v["wait_ms"], 43_200_000);
}
