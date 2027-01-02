use super::*;

#[test]
fn a_job_is_bound_to_one_worker_generation_expiry_and_frame() {
    let frame = blake3::hash(b"frame");
    let id = job_id("peer", "one", 123, frame);
    for changed in [
        job_id("other", "one", 123, frame),
        job_id("peer", "two", 123, frame),
        job_id("peer", "one", 124, frame),
        job_id("peer", "one", 123, blake3::hash(b"different")),
    ] {
        assert_ne!(id, changed);
    }
}

#[test]
fn neither_expired_nor_far_future_jobs_receive_a_new_execution_window() {
    assert_eq!(remaining(1000, 999), Some(Duration::from_millis(1)));
    for expires in [0, 999, 1000, 1001 + WORK_LIMIT.as_millis() as u64, u64::MAX] {
        assert_eq!(remaining(expires, 1000), None);
    }
}

#[test]
fn confirmation_is_single_use_and_dropping_an_offer_withdraws_it() {
    let dispatch = Dispatch::new(1);
    let id = blake3::hash(b"job");
    let pending = dispatch.register(id).unwrap();
    assert!(dispatch.register(id).is_err());
    assert!(dispatch.take(&id));
    assert!(!dispatch.take(&id));
    drop(pending);
    drop(dispatch.register(id).unwrap());
    assert!(!dispatch.take(&id));
}

#[tokio::test]
async fn management_requests_require_verified_peer_transport() {
    use tower::ServiceExt;
    let server = crate::tests::server::fixture_without_cells().await;
    let routes = router(server.clone());
    let id = blake3::hash(b"pending");
    let pending = server.pack_dispatch.register(id).unwrap();
    for path in [BUILD, CONFIRM] {
        let request = axum::http::Request::post(path)
            .body(axum::body::Body::from(id.as_bytes().to_vec()))
            .unwrap();
        let response = routes.clone().oneshot(request).await.unwrap();
        assert!(!response.status().is_success());
    }
    assert!(pending.dispatch.take(&id));
    crate::tests::server::close(&server).await;
}

#[test]
fn a_peer_response_must_unambiguously_name_the_confirmed_job_and_digest() {
    let id = blake3::hash(b"job");
    let hash = blake3::hash(b"response");
    let reply = |size| {
        let body = reqwest::Body::from(vec![0; size]);
        let reply = axum::http::Response::builder()
            .header(JOB, id.to_hex().as_str())
            .header(DIGEST, hash.to_hex().as_str())
            .body(body)
            .unwrap();
        reqwest::Response::from(reply)
    };
    assert_eq!(envelope(&reply(32), id).unwrap(), (32, hash));
    assert!(envelope(&reply(31), id).is_err());
    assert!(envelope(&reply(32), blake3::hash(b"other job")).is_err());
    for name in [JOB, DIGEST] {
        let mut duplicate = reply(32);
        duplicate
            .headers_mut()
            .append(name, id.to_hex().as_str().parse().unwrap());
        assert!(envelope(&duplicate, id).is_err());
        let mut missing = reply(32);
        missing.headers_mut().remove(name);
        assert!(envelope(&missing, id).is_err());
    }
}

#[tokio::test]
async fn connection_refusal_before_a_response_is_transport_loss() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let error = client
        .post(format!("https://{address}{BUILD}"))
        .send()
        .await
        .unwrap_err();
    assert!(lost(&error));
}

#[tokio::test(start_paused = true)]
async fn waiting_for_a_registration_is_bounded_and_cancellable() {
    let dispatch = Dispatch::new(2);
    let binding = Binding {
        repository: uuid::Uuid::nil(),
        placement: 1,
        epoch: 1,
        capture: [0; 32],
    };
    let peer = NodeView {
        id: "worker".into(),
        generation: "one".into(),
        address: "localhost:443".into(),
        lease_expires_at: 1,
        lease_current: true,
        protocol: 1,
        load: serde_json::Value::Null,
    };
    let cancel = CancellationToken::new();
    let open = async |peer: &NodeView| {
        let (prior, opening) = dispatch
            .registration(binding, peer, None, &cancel)
            .await
            .unwrap();
        assert!(prior.is_none());
        opening
    };
    let leader = open(&peer).await.unwrap();
    let mut replacement = peer.clone();
    replacement.generation = "two".into();
    assert!(open(&replacement).await.is_some());
    let waiting = cancel.child_token();
    let (result, ()) = tokio::join!(
        dispatch.registration(binding, &peer, None, &waiting),
        async {
            tokio::task::yield_now().await;
            waiting.cancel();
        },
    );
    assert!(matches!(result, Err(GitError::Cancelled)));
    let start = Instant::now();
    assert!(open(&peer).await.is_none());
    assert_eq!(start.elapsed(), OPEN_WAIT);
    drop(leader);
    assert!(open(&peer).await.is_some());
}
