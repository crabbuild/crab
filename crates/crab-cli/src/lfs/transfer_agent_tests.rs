use std::io::{BufReader, Cursor};
use std::sync::Arc;

use sha2::{Digest, Sha256};

use super::*;
use crab_git::lfs_pointer::hex_encode;
use crab_storage::{RetryPolicy, Store};

fn test_store() -> LfsObjectStore {
    let inner: Arc<dyn object_store::ObjectStore> = Arc::new(object_store::memory::InMemory::new());
    let policy = RetryPolicy {
        max_attempts: 2,
        base: std::time::Duration::from_millis(1),
        cap: std::time::Duration::from_millis(5),
    };
    let store = Store::with_retry(inner, policy);
    LfsObjectStore::new(store, "repo")
}

fn sha256_oid(data: &[u8]) -> [u8; 32] {
    let hash = Sha256::digest(data);
    let mut oid = [0u8; 32];
    oid.copy_from_slice(&hash);
    oid
}

#[test]
fn custom_transfer_concurrency_has_one_owner() {
    assert_eq!(effective_concurrency(true, 8), 1);
    assert_eq!(effective_concurrency(false, 0), 1);
    assert_eq!(effective_concurrency(false, 8), 8);
    assert_eq!(effective_concurrency(false, 101), 100);
}

/// Collect all JSON lines written to the output buffer.
fn parse_output_lines(output: &[u8]) -> Vec<serde_json::Value> {
    let text = String::from_utf8_lossy(output);
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

#[tokio::test]
async fn init_responds_with_empty_json() {
    let store = test_store();
    let input = concat!(
        r#"{"event":"init","operation":"upload","remote":"origin","concurrent":true,"concurrenttransfers":4}"#,
        "\n",
        r#"{"event":"terminate"}"#,
        "\n",
    );
    let reader = BufReader::new(Cursor::new(input.as_bytes().to_vec()));

    let shared_output = SharedOutput::new();
    let shared_clone = shared_output.clone();

    run_transfer_agent(reader, shared_output, store)
        .await
        .unwrap();

    let bytes = shared_clone.into_bytes();
    let lines = parse_output_lines(&bytes);
    assert!(!lines.is_empty(), "expected at least one output line");
    assert_eq!(lines[0], serde_json::json!({}));
}

#[tokio::test]
async fn upload_and_download_round_trip() {
    let inner: Arc<dyn object_store::ObjectStore> = Arc::new(object_store::memory::InMemory::new());
    let policy = RetryPolicy {
        max_attempts: 2,
        base: std::time::Duration::from_millis(1),
        cap: std::time::Duration::from_millis(5),
    };
    let data = b"hello transfer agent";
    let oid = sha256_oid(data);
    let oid_hex = hex_encode(&oid);

    // Write the test file to a temp location.
    let tmp = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(tmp.path(), data).unwrap();
    let tmp_path = serde_json::to_string(tmp.path()).unwrap();

    // Phase 1: upload.
    let upload_input = format!(
        r#"{{"event":"init","operation":"upload","remote":"origin","concurrent":true,"concurrenttransfers":1}}"#,
    ) + "\n"
        + &format!(
            r#"{{"event":"upload","oid":"{oid_hex}","size":{},"path":{tmp_path}}}"#,
            data.len(),
        )
        + "\n"
        + r#"{"event":"terminate"}"#
        + "\n";

    let reader = BufReader::new(Cursor::new(upload_input.into_bytes()));
    let shared_output = SharedOutput::new();
    let shared_clone = shared_output.clone();

    let upload_store = LfsObjectStore::new(
        Store::with_retry(Arc::clone(&inner), policy.clone()),
        "repo",
    );
    run_transfer_agent(reader, shared_output, upload_store)
        .await
        .unwrap();

    let bytes = shared_clone.into_bytes();
    let lines = parse_output_lines(&bytes);
    let upload_complete: Vec<_> = lines
        .iter()
        .filter(|v| v.get("event").and_then(|e| e.as_str()) == Some("complete"))
        .collect();
    assert!(!upload_complete.is_empty(), "expected upload complete");
    assert!(
        upload_complete[0].get("error").is_none(),
        "upload should succeed: {:?}",
        upload_complete[0],
    );

    // Phase 2: download (separate agent run, same backing store).
    let download_input = format!(
        r#"{{"event":"init","operation":"download","remote":"origin","concurrent":true,"concurrenttransfers":1}}"#,
    ) + "\n"
        + &format!(
            r#"{{"event":"download","oid":"{oid_hex}","size":{}}}"#,
            data.len(),
        )
        + "\n"
        + r#"{"event":"terminate"}"#
        + "\n";

    let reader = BufReader::new(Cursor::new(download_input.into_bytes()));
    let shared_output = SharedOutput::new();
    let shared_clone = shared_output.clone();

    let download_store = LfsObjectStore::new(Store::with_retry(Arc::clone(&inner), policy), "repo");
    run_transfer_agent(reader, shared_output, download_store)
        .await
        .unwrap();

    let bytes = shared_clone.into_bytes();
    let lines = parse_output_lines(&bytes);
    let download_complete: Vec<_> = lines
        .iter()
        .filter(|v| v.get("event").and_then(|e| e.as_str()) == Some("complete"))
        .collect();
    assert!(!download_complete.is_empty(), "expected download complete");
    assert!(
        download_complete[0].get("error").is_none(),
        "download should succeed: {:?}",
        download_complete[0],
    );
    let download_path = download_complete[0]
        .get("path")
        .and_then(|p| p.as_str())
        .expect("download complete should have a path");

    // Verify the downloaded file content.
    let downloaded = std::fs::read(download_path).unwrap();
    assert_eq!(downloaded, data);

    // Cleanup.
    let _ = std::fs::remove_file(download_path);
}

#[tokio::test]
async fn error_response_for_missing_object() {
    let store = test_store();
    let oid_hex = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    let input = format!(
        r#"{{"event":"init","operation":"download","remote":"origin","concurrent":true,"concurrenttransfers":2}}"#,
    ) + "\n"
        + &format!(r#"{{"event":"download","oid":"{oid_hex}","size":100}}"#,)
        + "\n"
        + r#"{"event":"terminate"}"#
        + "\n";

    let reader = BufReader::new(Cursor::new(input.as_bytes().to_vec()));
    let shared_output = SharedOutput::new();
    let shared_clone = shared_output.clone();

    run_transfer_agent(reader, shared_output, store)
        .await
        .unwrap();

    let bytes = shared_clone.into_bytes();
    let lines = parse_output_lines(&bytes);

    let complete_events: Vec<_> = lines
        .iter()
        .filter(|v| v.get("event").and_then(|e| e.as_str()) == Some("complete"))
        .collect();

    assert!(!complete_events.is_empty(), "expected a complete event");
    let complete = complete_events[0];
    let error = complete.get("error").expect("expected error in complete");
    assert_eq!(error.get("code").and_then(|c| c.as_u64()), Some(2));
}

#[tokio::test]
async fn progress_events_emitted_for_upload() {
    let store = test_store();
    let data = b"progress test data";
    let oid = sha256_oid(data);
    let oid_hex = hex_encode(&oid);

    let tmp = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(tmp.path(), data).unwrap();
    let tmp_path = serde_json::to_string(tmp.path()).unwrap();

    let input = format!(
        r#"{{"event":"init","operation":"upload","remote":"origin","concurrent":true,"concurrenttransfers":1}}"#,
    ) + "\n"
        + &format!(
            r#"{{"event":"upload","oid":"{oid_hex}","size":{},"path":{tmp_path}}}"#,
            data.len(),
        )
        + "\n"
        + r#"{"event":"terminate"}"#
        + "\n";

    let reader = BufReader::new(Cursor::new(input.as_bytes().to_vec()));
    let shared_output = SharedOutput::new();
    let shared_clone = shared_output.clone();

    run_transfer_agent(reader, shared_output, store)
        .await
        .unwrap();

    let bytes = shared_clone.into_bytes();
    let lines = parse_output_lines(&bytes);

    let progress_events: Vec<_> = lines
        .iter()
        .filter(|v| v.get("event").and_then(|e| e.as_str()) == Some("progress"))
        .collect();

    // Should have at least 2 progress events (start + final).
    assert!(
        progress_events.len() >= 2,
        "expected at least 2 progress events, got {}: {progress_events:?}",
        progress_events.len(),
    );

    // Final progress should have bytesSoFar == size.
    let final_progress = progress_events.last().unwrap();
    assert_eq!(
        final_progress.get("bytesSoFar").and_then(|v| v.as_u64()),
        Some(data.len() as u64),
    );
    let mut previous = 0;
    for event in progress_events {
        let current = event
            .get("bytesSoFar")
            .and_then(|value| value.as_u64())
            .expect("progress must contain bytesSoFar");
        assert!(current >= previous, "progress must be monotonic");
        previous = current;
    }
}

/// End-to-end proof that a multi-part upload routes through the bounded
/// streaming path and the downloaded bytes match.
#[tokio::test]
async fn large_upload_takes_streaming_path_and_succeeds() {
    // The memory backend happily holds the bytes; this asserts
    // correctness of the streaming path, not production throughput.
    let inner: Arc<dyn object_store::ObjectStore> = Arc::new(object_store::memory::InMemory::new());
    let policy = RetryPolicy {
        max_attempts: 2,
        base: std::time::Duration::from_millis(1),
        cap: std::time::Duration::from_millis(5),
    };
    let size = (8 * 1024 * 1024) + 1024;
    let data = vec![0xA5u8; size];
    let oid = sha256_oid(&data);
    let oid_hex = hex_encode(&oid);

    let tmp = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(tmp.path(), &data).unwrap();
    let tmp_path = serde_json::to_string(tmp.path()).unwrap();

    // Upload the large file.
    let upload_input = format!(
        r#"{{"event":"init","operation":"upload","remote":"origin","concurrent":true,"concurrenttransfers":1}}"#,
    ) + "\n"
        + &format!(r#"{{"event":"upload","oid":"{oid_hex}","size":{size},"path":{tmp_path}}}"#,)
        + "\n"
        + r#"{"event":"terminate"}"#
        + "\n";

    let reader = BufReader::new(Cursor::new(upload_input.into_bytes()));
    let shared_output = SharedOutput::new();
    let shared_clone = shared_output.clone();

    let upload_store = LfsObjectStore::new(
        Store::with_retry(Arc::clone(&inner), policy.clone()),
        "repo",
    );
    run_transfer_agent(reader, shared_output, upload_store)
        .await
        .unwrap();

    let bytes = shared_clone.into_bytes();
    let lines = parse_output_lines(&bytes);
    let complete_events: Vec<_> = lines
        .iter()
        .filter(|v| v.get("event").and_then(|e| e.as_str()) == Some("complete"))
        .collect();
    assert_eq!(complete_events.len(), 1, "expected one complete event");
    assert!(
        complete_events[0].get("error").is_none(),
        "streaming upload should succeed: {:?}",
        complete_events[0],
    );

    // And the bytes are actually on the remote, intact.
    let verify_store = LfsObjectStore::new(Store::with_retry(Arc::clone(&inner), policy), "repo");
    assert!(verify_store.exists(&oid).await.unwrap());
    let downloaded = verify_store.get(&oid).await.unwrap();
    assert_eq!(downloaded.len(), size);
    assert_eq!(Sha256::digest(&downloaded).as_slice(), oid.as_slice());
}

// --- SharedOutput helper for capturing Write output in tests ---

/// A thread-safe `Write` implementation that captures all written bytes.
#[derive(Clone)]
struct SharedOutput {
    inner: Arc<std::sync::Mutex<Vec<u8>>>,
}

impl SharedOutput {
    fn new() -> Self {
        Self {
            inner: Arc::new(std::sync::Mutex::new(Vec::new())),
        }
    }

    fn into_bytes(self) -> Vec<u8> {
        let guard = self.inner.lock().unwrap();
        guard.clone()
    }
}

impl Write for SharedOutput {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let mut inner = self.inner.lock().unwrap();
        inner.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

// --- Transfer agent protocol compliance tests ---

#[tokio::test]
async fn upload_before_init_returns_protocol_error() {
    let store = test_store();
    let data = b"test";
    let oid = sha256_oid(data);
    let oid_hex = hex_encode(&oid);

    // Upload event before init — should return LfsTransferProtocol error.
    let input =
        format!(r#"{{"event":"upload","oid":"{oid_hex}","size":4,"path":"/tmp/test"}}"#,) + "\n";

    let reader = BufReader::new(Cursor::new(input.into_bytes()));
    let shared_output = SharedOutput::new();

    let err = run_transfer_agent(reader, shared_output, store)
        .await
        .expect_err("upload before init must error");
    match err {
        CrabError::LfsTransferProtocol(msg) => {
            assert!(
                msg.contains("before init"),
                "expected 'before init' message, got: {msg}"
            );
        }
        other => panic!("expected LfsTransferProtocol, got {other:?}"),
    }
}

#[tokio::test]
async fn concurrent_uploads_complete_independently() {
    let store = test_store();

    // Create two test files.
    let data1 = b"first file content";
    let data2 = b"second file content";
    let oid1 = sha256_oid(data1);
    let oid2 = sha256_oid(data2);
    let oid1_hex = hex_encode(&oid1);
    let oid2_hex = hex_encode(&oid2);

    let tmp1 = tempfile::NamedTempFile::new().unwrap();
    let tmp2 = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(tmp1.path(), data1).unwrap();
    std::fs::write(tmp2.path(), data2).unwrap();
    let path1 = serde_json::to_string(tmp1.path()).unwrap();
    let path2 = serde_json::to_string(tmp2.path()).unwrap();

    let input = format!(
        r#"{{"event":"init","operation":"upload","remote":"origin","concurrenttransfers":4}}"#,
    ) + "\n"
        + &format!(
            r#"{{"event":"upload","oid":"{oid1_hex}","size":{},"path":{path1}}}"#,
            data1.len()
        )
        + "\n"
        + &format!(
            r#"{{"event":"upload","oid":"{oid2_hex}","size":{},"path":{path2}}}"#,
            data2.len()
        )
        + "\n"
        + r#"{"event":"terminate"}"#
        + "\n";

    let reader = BufReader::new(Cursor::new(input.into_bytes()));
    let shared_output = SharedOutput::new();
    let shared_clone = shared_output.clone();

    run_transfer_agent(reader, shared_output, store)
        .await
        .unwrap();

    let bytes = shared_clone.into_bytes();
    let lines = parse_output_lines(&bytes);

    let complete_events: Vec<_> = lines
        .iter()
        .filter(|v| v.get("event").and_then(|e| e.as_str()) == Some("complete"))
        .collect();

    assert_eq!(complete_events.len(), 2, "expected 2 complete events");
    for event in &complete_events {
        assert!(event.get("error").is_none(), "expected no error: {event:?}");
    }
}

#[tokio::test]
async fn malformed_json_line_is_fatal() {
    let store = test_store();
    let input = concat!(
        r#"{"event":"init","operation":"upload","remote":"origin","concurrenttransfers":2}"#,
        "\n",
        "{broken json!!!\n",
    );

    let reader = BufReader::new(Cursor::new(input.as_bytes().to_vec()));
    let shared_output = SharedOutput::new();

    let error = run_transfer_agent(reader, shared_output, store)
        .await
        .expect_err("malformed input must terminate the protocol");
    assert!(
        matches!(error, CrabError::LfsTransferProtocol(message) if message.contains("malformed transfer event"))
    );
}

async fn protocol_result_with_open_input(
    input: &str,
    output: impl Write + Send + 'static,
) -> Result<()> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let mut peer = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (reader, _) = listener.accept().unwrap();
    peer.write_all(input.as_bytes()).unwrap();
    let mut agent = tokio::spawn(run_transfer_agent(
        BufReader::new(reader),
        output,
        test_store(),
    ));
    let completed = tokio::time::timeout(std::time::Duration::from_secs(2), &mut agent).await;
    let reader_closed = if completed.is_ok() {
        peer.set_read_timeout(Some(std::time::Duration::from_secs(2)))
            .unwrap();
        matches!(std::io::Read::read(&mut peer, &mut [0_u8; 1]), Ok(0))
    } else {
        false
    };
    // Always unblock and join a regressed reader before failing the test;
    // aborting its async owner cannot stop an already-started blocking read.
    drop(peer);
    let result = match completed {
        Ok(result) => result.unwrap(),
        Err(error) => {
            let _ = agent.await;
            panic!("protocol termination waited for input EOF: {error}");
        }
    };
    assert!(
        reader_closed,
        "protocol returned without closing its reader"
    );
    result
}

#[tokio::test(flavor = "multi_thread")]
async fn fatal_protocol_decisions_do_not_wait_for_input_eof() {
    for input in [
        "{\"event\":\"init\",\"operation\":\"invalid\"}\n",
        "{\"event\":\"init\",\"operation\":\"download\"}\n{\"event\":\"init\",\"operation\":\"download\"}\n",
        "{\"event\":\"upload\",\"oid\":\"invalid\",\"size\":0,\"path\":\"unused\"}\n",
    ] {
        assert!(matches!(
            protocol_result_with_open_input(input, SharedOutput::new()).await,
            Err(CrabError::LfsTransferProtocol(_))
        ));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_init_response_joins_reader_without_input_eof() {
    let input = "{\"event\":\"init\",\"operation\":\"download\"}\n";
    let output = Cursor::new([0_u8; 0]);
    assert!(matches!(
        protocol_result_with_open_input(input, output).await,
        Err(CrabError::Io(_))
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn successful_terminate_joins_reader_without_input_eof() {
    let input = concat!(
        "{\"event\":\"init\",\"operation\":\"download\"}\n",
        "{\"event\":\"terminate\"}\n",
    );
    protocol_result_with_open_input(input, SharedOutput::new())
        .await
        .unwrap();
}

#[tokio::test]
async fn init_resolver_receives_operation_and_remote() {
    let seen = Arc::new(std::sync::Mutex::new(None));
    let resolver_seen = Arc::clone(&seen);
    let input = concat!(
        r#"{"event":"init","operation":"download","remote":"archive","concurrent":false}"#,
        "\n",
        r#"{"event":"terminate"}"#,
        "\n",
    );

    let reader = BufReader::new(Cursor::new(input.as_bytes().to_vec()));
    let output = SharedOutput::new();
    run_transfer_agent_with_resolver(reader, output, move |operation, remote| {
        let resolver_seen = Arc::clone(&resolver_seen);
        async move {
            *resolver_seen.lock().unwrap() = Some((operation, remote));
            Ok((test_store(), TransferAgentConfig::default()))
        }
    })
    .await
    .unwrap();

    assert_eq!(
        seen.lock().unwrap().as_ref(),
        Some(&("download".to_owned(), Some("archive".to_owned())))
    );
}

#[tokio::test]
async fn init_resolver_failure_is_reported_to_git_lfs() {
    let input = concat!(
        r#"{"event":"init","operation":"download","remote":"origin"}"#,
        "\n",
    );
    let reader = BufReader::new(Cursor::new(input.as_bytes().to_vec()));
    let output = SharedOutput::new();
    let output_clone = output.clone();

    let error = run_transfer_agent_with_resolver(reader, output, |_operation, _remote| async {
        Err::<(LfsObjectStore, TransferAgentConfig), _>(CrabError::Configuration {
            key: "lfs.remote".to_owned(),
            origin: "credentials unavailable".to_owned(),
        })
    })
    .await
    .expect_err("resolver failure must terminate the protocol");

    assert!(matches!(error, CrabError::Configuration { .. }));
    assert_eq!(
        parse_output_lines(&output_clone.into_bytes()),
        vec![serde_json::json!({
            "error": {
                "code": 32,
                "message": "configuration error [CRAB-E0050] in credentials unavailable: lfs.remote"
            }
        })]
    );
}

#[tokio::test]
async fn duplicate_init_is_fatal() {
    let input = concat!(
        r#"{"event":"init","operation":"download"}"#,
        "\n",
        r#"{"event":"init","operation":"download"}"#,
        "\n",
    );
    let reader = BufReader::new(Cursor::new(input.as_bytes().to_vec()));
    let error = run_transfer_agent(reader, SharedOutput::new(), test_store())
        .await
        .expect_err("duplicate init must terminate the protocol");
    assert!(
        matches!(error, CrabError::LfsTransferProtocol(message) if message.contains("duplicate init"))
    );
}

#[tokio::test]
async fn terminate_before_init_is_fatal() {
    let input = r#"{"event":"terminate"}
"#;
    let reader = BufReader::new(Cursor::new(input.as_bytes().to_vec()));
    let error = run_transfer_agent(reader, SharedOutput::new(), test_store())
        .await
        .expect_err("terminate before init must terminate the protocol");
    assert!(
        matches!(error, CrabError::LfsTransferProtocol(message) if message.contains("before init"))
    );
}

#[tokio::test]
async fn unknown_event_is_a_fatal_protocol_error() {
    let input = concat!(
        r#"{"event":"init","operation":"upload"}"#,
        "\n",
        r#"{"event":"not-a-transfer-event"}"#,
        "\n",
    );
    let reader = BufReader::new(Cursor::new(input.as_bytes().to_vec()));
    let error = run_transfer_agent(reader, SharedOutput::new(), test_store())
        .await
        .expect_err("unknown event must terminate the protocol");
    assert!(matches!(
        error,
        CrabError::LfsTransferProtocol(message) if message.contains("malformed transfer event")
    ));
}

#[tokio::test]
async fn declared_size_mismatch_is_reported_for_upload() {
    let store = test_store();
    let data = b"seven bytes";
    let oid = sha256_oid(data);
    let oid_hex = hex_encode(&oid);
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), data).unwrap();
    let input = format!(
        r#"{{"event":"init","operation":"upload"}}
{{"event":"upload","oid":"{oid_hex}","size":{},"path":{}}}
{{"event":"terminate"}}
"#,
        data.len() + 1,
        serde_json::to_string(file.path()).unwrap()
    );
    let reader = BufReader::new(Cursor::new(input.into_bytes()));
    let output = SharedOutput::new();
    let output_copy = output.clone();
    run_transfer_agent(reader, output, store).await.unwrap();
    let completes: Vec<_> = parse_output_lines(&output_copy.into_bytes())
        .into_iter()
        .filter(|value| value.get("event").and_then(|event| event.as_str()) == Some("complete"))
        .collect();
    assert_eq!(completes.len(), 1);
    assert!(completes[0].get("error").is_some());
}

#[tokio::test]
async fn missing_upload_path_is_reported_without_panicking() {
    let data = b"content";
    let oid_hex = hex_encode(&sha256_oid(data));
    let input = format!(
        r#"{{"event":"init","operation":"upload"}}
{{"event":"upload","oid":"{oid_hex}","size":{},"path":"/path/that/does/not/exist"}}
{{"event":"terminate"}}
"#,
        data.len()
    );
    let reader = BufReader::new(Cursor::new(input.into_bytes()));
    let output = SharedOutput::new();
    let output_copy = output.clone();
    run_transfer_agent(reader, output, test_store())
        .await
        .unwrap();
    let completes: Vec<_> = parse_output_lines(&output_copy.into_bytes())
        .into_iter()
        .filter(|value| value.get("event").and_then(|event| event.as_str()) == Some("complete"))
        .collect();
    assert_eq!(completes.len(), 1);
    assert!(completes[0].get("error").is_some());
}

#[tokio::test]
async fn duplicate_oid_requests_each_receive_one_completion() {
    let data = b"duplicate request";
    let oid_hex = hex_encode(&sha256_oid(data));
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), data).unwrap();
    let input = format!(
        r#"{{"event":"init","operation":"upload","concurrenttransfers":1}}
{{"event":"upload","oid":"{oid_hex}","size":{},"path":{}}}
{{"event":"upload","oid":"{oid_hex}","size":{},"path":{}}}
{{"event":"terminate"}}
"#,
        data.len(),
        serde_json::to_string(file.path()).unwrap(),
        data.len(),
        serde_json::to_string(file.path()).unwrap()
    );
    let reader = BufReader::new(Cursor::new(input.into_bytes()));
    let output = SharedOutput::new();
    let output_copy = output.clone();
    run_transfer_agent(reader, output, test_store())
        .await
        .unwrap();
    let completes: Vec<_> = parse_output_lines(&output_copy.into_bytes())
        .into_iter()
        .filter(|value| value.get("event").and_then(|event| event.as_str()) == Some("complete"))
        .collect();
    assert_eq!(completes.len(), 2);
    assert!(completes.iter().all(|value| value.get("error").is_none()));
}

#[tokio::test]
async fn invalid_oid_triggers_error_complete() {
    let store = test_store();
    let tmp = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(tmp.path(), b"content").unwrap();
    let path = serde_json::to_string(tmp.path()).unwrap();

    // OID with wrong length (not 64 chars).
    let bad_oid = "tooshort";

    let input = format!(
        r#"{{"event":"init","operation":"upload","remote":"origin","concurrenttransfers":1}}"#,
    ) + "\n"
        + &format!(r#"{{"event":"upload","oid":"{bad_oid}","size":7,"path":{path}}}"#)
        + "\n"
        + r#"{"event":"terminate"}"#
        + "\n";

    let reader = BufReader::new(Cursor::new(input.into_bytes()));
    let shared_output = SharedOutput::new();
    let shared_clone = shared_output.clone();

    run_transfer_agent(reader, shared_output, store)
        .await
        .unwrap();

    let bytes = shared_clone.into_bytes();
    let lines = parse_output_lines(&bytes);

    let complete_events: Vec<_> = lines
        .iter()
        .filter(|v| v.get("event").and_then(|e| e.as_str()) == Some("complete"))
        .collect();
    assert!(
        !complete_events.is_empty(),
        "expected complete event for invalid OID"
    );
    let error = complete_events[0]
        .get("error")
        .expect("expected error for invalid OID");
    assert_eq!(
        error.get("code").and_then(|c| c.as_u64()),
        Some(1),
        "expected error code 1 for invalid OID"
    );
}

#[tokio::test]
async fn non_hex_oid_triggers_error_complete() {
    let store = test_store();
    let tmp = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(tmp.path(), b"content").unwrap();
    let path = serde_json::to_string(tmp.path()).unwrap();

    // 64 chars but contains non-hex characters.
    let bad_oid = "gggggggggggggggggggggggggggggggggggggggggggggggggggggggggggggggg";

    let input = format!(
        r#"{{"event":"init","operation":"upload","remote":"origin","concurrenttransfers":1}}"#,
    ) + "\n"
        + &format!(r#"{{"event":"upload","oid":"{bad_oid}","size":7,"path":{path}}}"#)
        + "\n"
        + r#"{"event":"terminate"}"#
        + "\n";

    let reader = BufReader::new(Cursor::new(input.into_bytes()));
    let shared_output = SharedOutput::new();
    let shared_clone = shared_output.clone();

    run_transfer_agent(reader, shared_output, store)
        .await
        .unwrap();

    let bytes = shared_clone.into_bytes();
    let lines = parse_output_lines(&bytes);

    let complete_events: Vec<_> = lines
        .iter()
        .filter(|v| v.get("event").and_then(|e| e.as_str()) == Some("complete"))
        .collect();
    assert!(
        !complete_events.is_empty(),
        "expected complete event for non-hex OID"
    );
    let error = complete_events[0]
        .get("error")
        .expect("expected error for non-hex OID");
    assert_eq!(
        error.get("code").and_then(|c| c.as_u64()),
        Some(1),
        "expected error code 1 for non-hex OID"
    );
}
