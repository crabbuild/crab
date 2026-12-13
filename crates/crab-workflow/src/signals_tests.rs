use super::*;
use std::sync::Mutex as StdMutex;
use tempfile::TempDir;

/// Collect emitted events for assertion in tests.
fn event_collector() -> (EventSink, Arc<StdMutex<Vec<SupervisorEvent>>>) {
    let store: Arc<StdMutex<Vec<SupervisorEvent>>> = Arc::new(StdMutex::new(Vec::new()));
    let store_for_sink = Arc::clone(&store);
    let sink: EventSink = Arc::new(move |event| {
        store_for_sink.lock().unwrap().push(event);
    });
    (sink, store)
}

fn log_path(tmp: &TempDir) -> PathBuf {
    tmp.path().join("runs").join("r1").join("stage-test.log")
}

#[tokio::test(flavor = "multi_thread")]
async fn fast_child_reports_success() {
    let tmp = TempDir::new().unwrap();
    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c").arg("echo hello");

    let outcome = ChildSupervisor::new(cmd, log_path(&tmp))
        .run()
        .await
        .expect("supervisor must not error on clean exit");

    let status = outcome.exit_status.expect("status present");
    assert!(status.success(), "expected success, got {status:?}");
    assert_eq!(status.code(), Some(0));
    assert!(!outcome.timed_out);
    assert_eq!(outcome.signal, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn non_zero_exit_is_reported() {
    let tmp = TempDir::new().unwrap();
    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c").arg("exit 1");

    let outcome = ChildSupervisor::new(cmd, log_path(&tmp))
        .run()
        .await
        .unwrap();

    assert_eq!(outcome.exit_status.unwrap().code(), Some(1));
    assert!(!outcome.timed_out);
    assert_eq!(outcome.signal, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn timeout_escalates_sigterm_then_sigkill() {
    let tmp = TempDir::new().unwrap();

    // Trap SIGTERM so the child ignores it; only SIGKILL after
    // the grace window will take it down. Short grace window so
    // the test runs quickly.
    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c").arg("trap '' TERM; sleep 30");

    let (sink, events) = event_collector();

    let outcome = ChildSupervisor::new(cmd, log_path(&tmp))
        .with_timeout(Duration::from_millis(200))
        .with_graceful_shutdown(Duration::from_millis(300))
        .with_event_sink(sink)
        .run()
        .await
        .unwrap();

    assert!(outcome.timed_out, "expected timed_out: {outcome:?}");
    // The child was killed, so exit status has no code.
    assert_eq!(outcome.exit_status.unwrap().code(), None);
    assert_eq!(outcome.signal, Some(libc::SIGKILL));

    let events = events.lock().unwrap();
    let reasons: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            SupervisorEvent::SignalSent { reason, signal } => Some((*reason, *signal)),
            _ => None,
        })
        .collect();
    assert_eq!(
        reasons,
        vec![
            (EscalationReason::Timeout, Signal::Term),
            (EscalationReason::GracefulShutdownExpired, Signal::Kill),
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn stderr_tail_captures_trailing_bytes() {
    let tmp = TempDir::new().unwrap();

    // Emit 100 KiB of stderr so the tail only keeps the last
    // ~8 KiB (default). We make each line distinct so we can
    // verify the tail matches the end of the stream.
    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c")
        .arg("for i in $(seq 1 4000); do echo \"err line $i\" 1>&2; done");

    let outcome = ChildSupervisor::new(cmd, log_path(&tmp))
        .with_stderr_tail_bytes(1024)
        .run()
        .await
        .unwrap();

    assert!(outcome.exit_status.unwrap().success());
    assert!(
        outcome.stderr_tail.len() <= 1024,
        "tail must respect cap, got {}",
        outcome.stderr_tail.len()
    );
    // Last-emitted line should land in the tail. The loop
    // writes up through "err line 4000".
    assert!(
        outcome.stderr_tail.contains("err line 4000"),
        "tail missing final line: {:?}",
        outcome.stderr_tail
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn log_file_contains_stdout_and_stderr() {
    let tmp = TempDir::new().unwrap();
    let log = log_path(&tmp);

    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c").arg("echo out-alpha; echo err-beta 1>&2");

    let _ = ChildSupervisor::new(cmd, log.clone()).run().await.unwrap();

    let contents = std::fs::read_to_string(&log).expect("log file created");
    assert!(
        contents.contains("out-alpha"),
        "missing stdout: {contents:?}"
    );
    assert!(
        contents.contains("err-beta"),
        "missing stderr: {contents:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn relayed_sigint_marks_stage_aborted() {
    // Build a child that respects SIGINT (default shell
    // behavior). Send SIGINT directly to the child after it
    // starts; the supervisor reaps the child and reports the
    // terminating signal in the outcome.
    let tmp = TempDir::new().unwrap();

    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c").arg("sleep 30");

    let (sink, events) = event_collector();
    let events_for_killer = Arc::clone(&events);

    // Fire SIGINT at the child as soon as we see the Started
    // event. Runs on the test runtime, not inside the
    // supervisor, so it races the pump loop — that's fine.
    let killer = tokio::spawn(async move {
        loop {
            {
                let guard = events_for_killer.lock().unwrap();
                if let Some(SupervisorEvent::Started { pid }) = guard.first() {
                    send_signal(*pid, Signal::Int);
                    return;
                }
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    });

    let outcome = ChildSupervisor::new(cmd, log_path(&tmp))
        .with_event_sink(sink)
        .run()
        .await
        .unwrap();

    killer.await.unwrap();

    assert_eq!(
        outcome.signal,
        Some(libc::SIGINT),
        "expected SIGINT termination, got {outcome:?}"
    );
    assert!(!outcome.timed_out);
}

#[test]
fn ring_tail_keeps_only_last_cap_bytes() {
    let mut tail = RingTail::new(8);
    tail.push(b"0123");
    tail.push(b"4567");
    tail.push(b"89ABCDEF");
    // Final contents should be the last 8 bytes of
    // "0123456789ABCDEF" → "89ABCDEF".
    assert_eq!(tail.snapshot(), "89ABCDEF");
}

#[test]
fn ring_tail_handles_single_chunk_over_capacity() {
    let mut tail = RingTail::new(4);
    tail.push(b"abcdefghij");
    assert_eq!(tail.snapshot(), "ghij");
}

#[test]
fn ring_tail_disabled_when_cap_zero() {
    let mut tail = RingTail::new(0);
    tail.push(b"anything");
    assert_eq!(tail.snapshot(), "");
}

#[test]
fn stage_log_path_layout_matches_spec() {
    let root = Path::new("/repo/.crab/workflow");
    let got = stage_log_path(root, "01930abc-dead-beef", "train");
    assert_eq!(
        got,
        Path::new("/repo/.crab/workflow/runs/01930abc-dead-beef/stage-train.log")
    );
}
