use super::*;

use serde::Deserialize;

/// Minimal payload for testing.
#[derive(Serialize, Deserialize, Debug, PartialEq)]
struct TestPayload {
    value: u64,
}

/// Parsed event envelope for assertions.
#[derive(Deserialize, Debug)]
struct ParsedEvent {
    schema: String,
    version: String,
    timestamp: String,
    #[serde(rename = "type")]
    event_type: String,
    data: TestPayload,
}

use std::cell::RefCell;
use std::rc::Rc;

/// Shared buffer that implements `Write`, allowing us to inspect
/// the output after the `JsonlStream` is dropped.
#[derive(Clone)]
struct SharedBuf(Rc<RefCell<Vec<u8>>>);

impl SharedBuf {
    fn new() -> Self {
        Self(Rc::new(RefCell::new(Vec::new())))
    }

    fn to_string(&self) -> String {
        String::from_utf8(self.0.borrow().clone()).expect("invalid utf-8")
    }
}

impl Write for SharedBuf {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.borrow_mut().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn schema_events_are_visible_before_terminal_result() {
    let buf = SharedBuf::new();
    let mut stream = JsonlStream::new("workflow.stage.event", "1.0", buf.clone());
    stream
        .emit_schema_event("workflow.stage.started", "event", TestPayload { value: 1 })
        .unwrap();
    let event: ParsedEvent = serde_json::from_str(&buf.to_string()).unwrap();
    assert_eq!(event.schema, "workflow.stage.started");
}

#[test]
fn emit_result_writes_valid_jsonl_line() {
    let buf = SharedBuf::new();
    let mut stream = JsonlStream::new("test.event", "1.0", buf.clone());
    stream.emit_result(TestPayload { value: 42 }).unwrap();
    drop(stream);

    let output = buf.to_string();
    let lines: Vec<&str> = output.lines().collect();
    assert_eq!(lines.len(), 1);

    let parsed: ParsedEvent = serde_json::from_str(lines[0]).expect("invalid JSON");
    assert_eq!(parsed.schema, "test.event");
    assert_eq!(parsed.version, "1.0");
    assert_eq!(parsed.event_type, "result");
    assert_eq!(parsed.data, TestPayload { value: 42 });
    assert!(parsed.timestamp.ends_with('Z'));
}

#[test]
fn emit_snapshot_writes_snapshot_event() {
    let buf = SharedBuf::new();
    let mut stream = JsonlStream::new("test.event", "1.0", buf.clone());
    stream.emit_snapshot(TestPayload { value: 42 }).unwrap();
    drop(stream);

    let output = buf.to_string();
    let lines: Vec<&str> = output.lines().collect();
    assert_eq!(lines.len(), 1);

    let parsed: ParsedEvent = serde_json::from_str(lines[0]).expect("invalid JSON");
    assert_eq!(parsed.schema, "test.event");
    assert_eq!(parsed.version, "1.0");
    assert_eq!(parsed.event_type, "snapshot");
    assert_eq!(parsed.data, TestPayload { value: 42 });
}

#[test]
fn each_line_ends_with_newline() {
    let buf = SharedBuf::new();
    let mut stream = JsonlStream::new("t", "1.0", buf.clone());
    stream.emit_file_done(TestPayload { value: 1 }).unwrap();
    stream.emit_xorb_done(TestPayload { value: 2 }).unwrap();
    stream.emit_warning(TestPayload { value: 3 }).unwrap();
    stream.emit_result(TestPayload { value: 4 }).unwrap();
    drop(stream);

    let output = buf.to_string();
    assert!(output.ends_with('\n'));
    for line in output.lines() {
        let _: serde_json::Value = serde_json::from_str(line).expect("invalid JSON line");
    }
    assert_eq!(output.lines().count(), 4);
}

#[test]
fn emit_progress_rate_limits() {
    let buf = SharedBuf::new();
    let mut stream = JsonlStream::new("t", "1.0", buf.clone());

    // First progress should always emit.
    assert!(stream.emit_progress(TestPayload { value: 1 }).unwrap());

    // Immediate second call should be suppressed.
    assert!(!stream.emit_progress(TestPayload { value: 2 }).unwrap());
    drop(stream);

    let output = buf.to_string();
    assert_eq!(output.lines().count(), 1);
}

#[test]
fn completion_events_never_rate_limited() {
    let buf = SharedBuf::new();
    let mut stream = JsonlStream::new("t", "1.0", buf.clone());

    for i in 0..10 {
        stream.emit_file_done(TestPayload { value: i }).unwrap();
    }
    drop(stream);

    let output = buf.to_string();
    assert_eq!(output.lines().count(), 10);
}

#[test]
fn progress_timer_resets_only_on_progress() {
    let buf = SharedBuf::new();
    let mut stream = JsonlStream::new("t", "1.0", buf.clone());

    // Emit first progress.
    assert!(stream.emit_progress(TestPayload { value: 1 }).unwrap());

    // file_done events should NOT reset the progress timer.
    for i in 0..5 {
        stream.emit_file_done(TestPayload { value: i }).unwrap();
    }

    // Immediate second progress should still be suppressed.
    assert!(!stream.emit_progress(TestPayload { value: 2 }).unwrap());
    drop(stream);

    let output = buf.to_string();
    // 1 progress + 5 file_done = 6 lines
    assert_eq!(output.lines().count(), 6);
}

#[test]
fn event_types_are_correct() {
    let buf = SharedBuf::new();
    let mut stream = JsonlStream::new("t", "1.0", buf.clone());
    stream.emit_progress(TestPayload { value: 0 }).unwrap();
    stream.emit_file_done(TestPayload { value: 0 }).unwrap();
    stream.emit_xorb_done(TestPayload { value: 0 }).unwrap();
    stream.emit_warning(TestPayload { value: 0 }).unwrap();
    stream.emit_result(TestPayload { value: 0 }).unwrap();
    drop(stream);

    let output = buf.to_string();
    let types: Vec<String> = output
        .lines()
        .map(|line| {
            let v: serde_json::Value = serde_json::from_str(line).unwrap();
            v["type"].as_str().unwrap().to_owned()
        })
        .collect();

    assert_eq!(
        types,
        vec!["progress", "file_done", "xorb_done", "warning", "result"]
    );
}

#[test]
fn emit_error_writes_result_type() {
    let buf = SharedBuf::new();
    let mut stream = JsonlStream::new("t", "1.0", buf.clone());
    stream.emit_error(TestPayload { value: 99 }).unwrap();
    drop(stream);

    let output = buf.to_string();
    let parsed: ParsedEvent = serde_json::from_str(output.trim()).expect("invalid JSON");
    // emit_error writes a "result" type event (terminal event with error payload).
    assert_eq!(parsed.event_type, "result");
    assert_eq!(parsed.data, TestPayload { value: 99 });
}

#[test]
fn emit_error_info_writes_error_field() {
    let buf = SharedBuf::new();
    let mut stream = JsonlStream::new("add.event", "1.0", buf.clone());

    let error_info = ErrorInfo {
        code: "CRAB-E0090".to_owned(),
        category: crate::core::output::ErrorCategory::Cancelled,
        message: "operation cancelled".to_owned(),
        retryable: false,
        details: serde_json::Value::Null,
        source_chain: vec![],
    };
    stream.emit_error_info(error_info).unwrap();
    drop(stream);

    let output = buf.to_string();
    let v: serde_json::Value = serde_json::from_str(output.trim()).expect("invalid JSON");

    assert_eq!(v["schema"], "add.event");
    assert_eq!(v["version"], "1.0");
    assert_eq!(v["type"], "result");
    assert_eq!(v["error"]["code"], "CRAB-E0090");
    assert_eq!(v["error"]["category"], "cancelled");
    assert_eq!(v["error"]["message"], "operation cancelled");
    // No "data" field should be present.
    assert!(
        v.get("data").is_none(),
        "error event should not have a data field"
    );
}

// --- Workflow stage event tests --------------------------------

/// The seven `workflow.stage.*` events stamp the envelope's
/// `schema` field with their canonical schema name (not the
/// stream's umbrella schema). This is what lets jsonl consumers
/// dispatch on `schema` without inspecting the payload shape.
#[test]
fn workflow_stage_events_carry_per_event_schema() {
    use crate::core::output::event_payloads::{
        WorkflowStageCacheChecked, WorkflowStageCommitted, WorkflowStageFailed,
        WorkflowStageHashed, WorkflowStageOut, WorkflowStageProduced, WorkflowStageRunning,
        WorkflowStageStarted,
    };

    let buf = SharedBuf::new();
    let mut stream = JsonlStream::new("workflow.stage.event", "1.0", buf.clone());

    let started = WorkflowStageStarted {
        stage: "s".to_owned(),
        stage_hash: "h".to_owned(),
        attempt: 1,
        elapsed_ms: None,
    };
    let cache = WorkflowStageCacheChecked {
        stage: "s".to_owned(),
        stage_hash: "h".to_owned(),
        hit: false,
        hit_source: "none".to_owned(),
        elapsed_ms: None,
    };
    let running = WorkflowStageRunning {
        stage: "s".to_owned(),
        stage_hash: "h".to_owned(),
        pid: 1,
        attempt: 1,
        started_at: "t".to_owned(),
    };
    let produced = WorkflowStageProduced {
        stage: "s".to_owned(),
        stage_hash: "h".to_owned(),
        exit_code: 0,
        elapsed_ms: None,
    };
    let hashed = WorkflowStageHashed {
        stage: "s".to_owned(),
        stage_hash: "h".to_owned(),
        outs: vec![WorkflowStageOut {
            path: "a".into(),
            file_hash: "b3:aa".to_owned(),
            size: 1,
        }],
        elapsed_ms: None,
    };
    let committed = WorkflowStageCommitted {
        stage: "s".to_owned(),
        stage_hash: "h".to_owned(),
        duration_ms: 10,
        attempts: 1,
        cache_hit: false,
        elapsed_ms: None,
    };
    let failed = WorkflowStageFailed {
        stage: "s".to_owned(),
        stage_hash: "h".to_owned(),
        reason: "exit_nonzero".to_owned(),
        exit_code: Some(1),
        signal: None,
        timed_out: false,
        stderr_tail: None,
        elapsed_ms: None,
    };

    stream
        .emit_workflow_stage_event(&WorkflowStageEvent::Started(&started))
        .unwrap();
    assert_eq!(
        buf.to_string().lines().count(),
        1,
        "stage start must be live"
    );
    stream
        .emit_workflow_stage_event(&WorkflowStageEvent::CacheChecked(&cache))
        .unwrap();
    stream
        .emit_workflow_stage_event(&WorkflowStageEvent::Running(&running))
        .unwrap();
    stream
        .emit_workflow_stage_event(&WorkflowStageEvent::Produced(&produced))
        .unwrap();
    stream
        .emit_workflow_stage_event(&WorkflowStageEvent::Hashed(&hashed))
        .unwrap();
    stream
        .emit_workflow_stage_event(&WorkflowStageEvent::Committed(&committed))
        .unwrap();
    stream
        .emit_workflow_stage_event(&WorkflowStageEvent::Failed(&failed))
        .unwrap();
    drop(stream);

    let output = buf.to_string();
    let lines: Vec<&str> = output.lines().collect();
    assert_eq!(lines.len(), 7);

    let schemas: Vec<String> = lines
        .iter()
        .map(|line| {
            let v: serde_json::Value = serde_json::from_str(line).unwrap();
            v["schema"].as_str().unwrap().to_owned()
        })
        .collect();

    assert_eq!(
        schemas,
        vec![
            "workflow.stage.started",
            "workflow.stage.cache_checked",
            "workflow.stage.running",
            "workflow.stage.produced",
            "workflow.stage.hashed",
            "workflow.stage.committed",
            "workflow.stage.failed",
        ]
    );

    // Every line also carries event_type = "event" and the
    // matching payload fields.
    for line in &lines {
        let v: serde_json::Value = serde_json::from_str(line).unwrap();
        assert_eq!(v["type"], "event");
        assert_eq!(v["version"], "1.0");
        assert!(v["timestamp"].as_str().unwrap().ends_with('Z'));
        assert_eq!(v["data"]["stage"], "s");
        assert_eq!(v["data"]["stage_hash"], "h");
    }
}

/// Payload-specific fields reach the consumer intact. Guards
/// against refactors that accidentally re-shape the envelope.
#[test]
fn workflow_stage_failed_surfaces_reason_and_exit_code() {
    use crate::core::output::event_payloads::WorkflowStageFailed;

    let buf = SharedBuf::new();
    let mut stream = JsonlStream::new("workflow.stage.event", "1.0", buf.clone());
    let payload = WorkflowStageFailed {
        stage: "train".to_owned(),
        stage_hash: "abc".to_owned(),
        reason: "timeout".to_owned(),
        exit_code: None,
        signal: None,
        timed_out: true,
        stderr_tail: None,
        elapsed_ms: None,
    };
    stream
        .emit_workflow_stage_event(&WorkflowStageEvent::Failed(&payload))
        .unwrap();
    drop(stream);

    let output = buf.to_string();
    let v: serde_json::Value = serde_json::from_str(output.trim()).unwrap();
    assert_eq!(v["schema"], "workflow.stage.failed");
    assert_eq!(v["data"]["reason"], "timeout");
    assert_eq!(v["data"]["timed_out"], true);
    assert!(v["data"].get("exit_code").is_none());
}
