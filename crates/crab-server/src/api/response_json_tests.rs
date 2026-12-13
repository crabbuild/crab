use super::*;
use http_body::Body as _;
use http_body_util::BodyExt;

#[test]
fn small_json_does_not_allocate_the_response_ceiling() {
    let mut writer = BoundedWriter::new(MAX_BYTES).unwrap();
    serde_json::to_writer(&mut writer, &serde_json::json!({"text": "small"})).unwrap();
    assert_eq!(
        writer.chunks.iter().map(Vec::capacity).sum::<usize>(),
        CHUNK_BYTES
    );
}

#[tokio::test]
async fn small_output_keeps_only_one_chunk_of_admission() {
    let runtime = Arc::new(RemoteGitRuntime::default());
    let mut body = encode(&runtime, &CancellationToken::new(), "small", 0, 512)
        .await
        .unwrap();
    let frame = body.frame().await.unwrap().unwrap();
    drop(body);
    let held = runtime.snapshot().await.resident_bytes;
    drop(frame);
    let released = runtime.snapshot().await.resident_bytes;
    runtime.shutdown().await;
    assert!((CHUNK_BYTES..CHUNK_BYTES * 2).contains(&held) && released == 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn small_encoding_does_not_wait_for_large_cpu_work() {
    let runtime = Arc::new(
        RemoteGitRuntime::new(
            crab_remote_git::RuntimeOptions {
                max_decode_concurrency: 1,
                ..Default::default()
            },
            Arc::new(crab_remote_git::NoopMetrics),
        )
        .unwrap(),
    );
    let (ready, started) = tokio::sync::oneshot::channel();
    let (release, held) = std::sync::mpsc::channel::<()>();
    let worker_runtime = runtime.clone();
    let worker = tokio::spawn(async move {
        worker_runtime
            .run_cpu(&CancellationToken::new(), move || {
                ready.send(()).unwrap();
                let _ = held.recv();
                Ok(())
            })
            .await
    });
    started.await.unwrap();
    let result = tokio::time::timeout(
        std::time::Duration::from_millis(500),
        encode(&runtime, &CancellationToken::new(), "small", 0, 512),
    )
    .await;
    let large = tokio::time::timeout(
        std::time::Duration::from_millis(200),
        encode(
            &runtime,
            &CancellationToken::new(),
            "a".repeat(CHUNK_BYTES * 2),
            0,
            MAX_BYTES,
        ),
    )
    .await;
    drop(release);
    worker.await.unwrap().unwrap();
    let complete = (matches!(result, Ok(Ok(_))), large.is_err());
    runtime.shutdown().await;
    assert_eq!(complete, (true, true));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cached_small_blame_does_not_wait_for_large_cpu_work() {
    use crab_metadata::capsule_protocol::{Capsule, CapsuleRefEdit, CapsuleTransaction};
    use tower::ServiceExt;

    let history = crate::tests::git::history_with_blob(b"source line\n");
    let commit = history.oids[0].clone();
    let mut server = crate::tests::server::fixture_without_cells().await;
    Arc::get_mut(&mut server).unwrap().runtime = Arc::new(
        RemoteGitRuntime::new(
            crab_remote_git::RuntimeOptions {
                max_decode_concurrency: 1,
                ..Default::default()
            },
            Arc::new(crab_remote_git::NoopMetrics),
        )
        .unwrap(),
    );
    let repository = server.repositories.values().pop().unwrap();
    let root = crab_write::capsule_protocol::open_root(&repository.layout)
        .await
        .unwrap();
    let transaction = CapsuleTransaction::new(
        root.record().digest(),
        vec![CapsuleRefEdit::new(
            "refs/heads/main",
            None,
            Some(commit.clone()),
            None,
        )],
    )
    .unwrap();
    let capsule = Capsule::build(&transaction, vec![history.pack], Vec::new()).unwrap();
    crab_write::capsule_protocol::publish(&repository.layout, root, &transaction, capsule)
        .await
        .unwrap();
    let app = crate::server::http::router(server.clone());
    let request = || {
        axum::http::Request::builder()
            .uri(format!(
                "/api/repos/team/repo/blame?rev={commit}&path=asset"
            ))
            .header("host", "localhost")
            .body(Body::empty())
            .unwrap()
    };
    let seeded = app.clone().oneshot(request()).await.unwrap();
    assert_eq!(seeded.status(), axum::http::StatusCode::OK);
    let expected = seeded.into_body().collect().await.unwrap().to_bytes();
    let (ready, started) = tokio::sync::oneshot::channel();
    let (release, held) = std::sync::mpsc::channel::<()>();
    let runtime = server.runtime.clone();
    let worker = tokio::spawn(async move {
        runtime
            .run_cpu(&CancellationToken::new(), move || {
                ready.send(()).unwrap();
                let _ = held.recv();
                Ok(())
            })
            .await
    });
    started.await.unwrap();
    let response = tokio::time::timeout(
        std::time::Duration::from_millis(500),
        app.oneshot(request()),
    )
    .await;
    drop(release);
    worker.await.unwrap().unwrap();
    let identical = match response {
        Ok(Ok(response)) if response.status() == axum::http::StatusCode::OK => {
            response.into_body().collect().await.unwrap().to_bytes() == expected
        }
        _ => false,
    };
    drop(expected);
    crate::tests::server::close(&server).await;
    assert!(
        identical,
        "cached small blame waited for occupied CPU capacity"
    );
}

#[test]
fn blame_encoding_bound_covers_lossy_text_hex_and_numeric_extremes() {
    use crab_remote_git::{Blame, BlameRange, Commit, GitPath, Signature};

    let id = gix_hash::ObjectId::from_hex(b"1111111111111111111111111111111111111111").unwrap();
    for repetitions in [0, 1, 2048] {
        let text = Bytes::from([0, b'"', b'\\', b'\n', 0xff].repeat(repetitions));
        let author = Signature {
            name: text.clone(),
            email: Bytes::new(),
            seconds: i64::MIN,
            offset_seconds: i32::MAX,
        };
        let commit = Commit {
            oid: id,
            tree: id,
            parents: vec![id; 16],
            author: author.clone(),
            committer: author,
            encoding: None,
            message: text,
            signature_headers: Vec::new(),
        };
        let blame = Blame {
            commit: id,
            path: GitPath::root(),
            ranges: vec![BlameRange {
                start: u64::MAX,
                lines: u64::MAX,
                commit,
                source_path: GitPath::root(),
            }],
        };
        let (_, maximum) = blame_encoding_budget(&blame);
        let range = &blame.ranges[0];
        let value = serde_json::json!({
            "ranges": [{"start":range.start,"lines":range.lines,"commit":commit_json(&range.commit)}],
            "commit":blame.commit.to_string(),"generation":u64::MAX,
        });
        assert!(serde_json::to_vec(&value).unwrap().len() <= maximum);
    }
}

#[tokio::test]
async fn chunk_boundaries_preserve_exact_json_and_content_length() {
    let runtime = Arc::new(RemoteGitRuntime::default());
    for length in [0, CHUNK_BYTES - 1, CHUNK_BYTES * 2, MAX_BYTES - 2] {
        let value = "a".repeat(length);
        let expected = serde_json::to_vec(&value).unwrap();
        let body = encode(&runtime, &CancellationToken::new(), value, 0, MAX_BYTES)
            .await
            .unwrap();
        assert_eq!(body.size_hint().exact(), Some(expected.len() as u64));
        assert_eq!(body.collect().await.unwrap().to_bytes(), expected);
    }
    runtime.shutdown().await;
}

#[tokio::test]
async fn oversized_encoding_errors_before_publishing_a_body() {
    let runtime = Arc::new(RemoteGitRuntime::default());
    let result = encode(
        &runtime,
        &CancellationToken::new(),
        "a".repeat(MAX_BYTES - 1),
        0,
        MAX_BYTES,
    )
    .await;
    assert!(
        matches!(result, Err(Error::LimitExceeded { maximum, .. }) if maximum == MAX_BYTES as u64)
    );
    assert_eq!(runtime.snapshot().await.resident_bytes, 0);
    runtime.shutdown().await;
}

#[tokio::test]
async fn transport_slice_retains_output_admission_after_body_drop() {
    let runtime = Arc::new(RemoteGitRuntime::default());
    let mut body = encode(
        &runtime,
        &CancellationToken::new(),
        "a".repeat(CHUNK_BYTES * 2),
        0,
        MAX_BYTES,
    )
    .await
    .unwrap();
    let bytes = body.frame().await.unwrap().unwrap().into_data().unwrap();
    let held = bytes.slice(1..2);
    drop(bytes);
    drop(body);
    assert!(runtime.snapshot().await.resident_bytes >= MAX_BYTES);
    drop(held);
    assert_eq!(runtime.snapshot().await.resident_bytes, 0);
    runtime.shutdown().await;
}
