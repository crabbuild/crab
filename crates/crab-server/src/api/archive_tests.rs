use super::*;

#[test]
fn archive_paths_cannot_escape_the_repository_root() {
    assert_eq!(
        archive_path(b".././.\\name/%file"),
        "%2E%2E/%2E/.%5Cname/%25file"
    );
    assert_eq!(archive_path(b"valid/\xffname"), "valid/%FF%6E%61%6D%65");
}

#[test]
fn archive_response_writer_enforces_encoded_byte_limit_once() {
    let (sender, _receiver) = mpsc::channel(1);
    let mut writer = ChannelWriter {
        sender,
        receiver_closed: false,
        failed: false,
        written: 0,
        maximum: 1,
    };

    assert!(writer.write_all(b"too large").is_err());
    assert!(writer.write_all(b"cleanup").is_ok());
}

#[tokio::test(flavor = "multi_thread")]
async fn closed_response_still_finishes_zip_cleanup() {
    let (messages, receiver) = mpsc::channel(1);
    messages.send(ArchiveMessage::Finish).await.unwrap();
    drop(messages);
    let (output, response) = mpsc::channel(1);
    drop(response);

    tokio::task::spawn_blocking(move || {
        write_zip(
            "repo-1111111",
            receiver,
            ChannelWriter {
                sender: output,
                receiver_closed: false,
                failed: false,
                written: 0,
                maximum: ARCHIVE_RESPONSE_BYTES,
            },
        )
    })
    .await
    .unwrap()
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn archive_http_body_requires_completed_traversal() {
    use futures_util::StreamExt;
    use std::time::Duration;

    for abort in [false, true] {
        let semaphore = Arc::new(tokio::sync::Semaphore::new(1));
        let admission = Arc::clone(&semaphore);
        let gate = Arc::new(tokio::sync::Notify::new());
        let body_gate = Arc::clone(&gate);
        let app = axum::Router::new().route(
            "/archive.zip",
            axum::routing::get(move || {
                let admission = Arc::clone(&admission);
                let gate = Arc::clone(&body_gate);
                async move {
                    let permit = admission.acquire_owned().await.unwrap();
                    let (messages, entries) = mpsc::channel(1);
                    let (output, receiver) = mpsc::channel(1);
                    spawn_zip_writer("repo-1111111".into(), entries, output);
                    messages
                        .send(if abort {
                            ArchiveMessage::Abort
                        } else {
                            ArchiveMessage::Finish
                        })
                        .await
                        .unwrap();
                    drop(messages);
                    let body =
                        response_body(receiver, permit, CancellationToken::new().drop_guard());
                    // Delay body polling until the client sees headers, so an
                    // abort exercises HTTP framing after a successful status.
                    let delayed = futures_util::stream::once(async move {
                        gate.notified().await;
                        body
                    })
                    .flat_map(Body::into_data_stream);
                    Body::from_stream(delayed)
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let stop = CancellationToken::new();
        let stopped = stop.clone();
        let http = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(stopped.cancelled_owned())
                .await
                .unwrap();
        });
        let client = reqwest::Client::builder()
            .http1_only()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        let response = client
            .get(format!("http://{address}/archive.zip"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(!response.headers().contains_key(header::CONTENT_LENGTH));
        assert_eq!(semaphore.available_permits(), 0);
        gate.notify_one();
        let result = response.bytes().await;
        stop.cancel();
        tokio::time::timeout(Duration::from_secs(5), http)
            .await
            .unwrap()
            .unwrap();
        if abort {
            assert!(
                matches!(result, Err(ref error) if !error.is_timeout()),
                "aborted traversal must fail the HTTP body without a client timeout"
            );
        } else {
            let mut archive = zip::ZipArchive::new(io::Cursor::new(result.unwrap())).unwrap();
            assert_eq!(archive.by_index(0).unwrap().name(), "repo-1111111/");
        }
        assert_eq!(semaphore.available_permits(), 1);
    }
}

#[tokio::test]
async fn dropping_response_cancels_and_releases_transfer() {
    let semaphore = Arc::new(tokio::sync::Semaphore::new(1));
    let permit = Arc::clone(&semaphore).acquire_owned().await.unwrap();
    let cancellation = CancellationToken::new();
    let (_sender, receiver) = mpsc::channel(1);
    let body = response_body(receiver, permit, cancellation.clone().drop_guard());

    drop(body);

    assert!(cancellation.is_cancelled());
    assert_eq!(semaphore.available_permits(), 1);
}
