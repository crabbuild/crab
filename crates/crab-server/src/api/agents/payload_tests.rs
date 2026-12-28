use super::*;
use crate::cells::agents::page_path;
use axum::body::Body;
use tower::ServiceExt;

const MANAGEMENT: &str = "/internal/repositories/team/private/agent-admission";

async fn admission(h: &Harness) -> Value {
    let router = crate::server::management::router(h.server.clone(), Router::new());
    let get = axum::http::Request::builder()
        .uri(MANAGEMENT)
        .body(Body::empty())
        .unwrap();
    let result = router.oneshot(get).await.unwrap();
    assert_eq!(result.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(result.into_body(), 2048)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

async fn set_drain(h: &Harness, status: &Value, draining: bool) -> StatusCode {
    let router = crate::server::management::router(h.server.clone(), Router::new());
    let input = json!({"repository":status["repository"],"owner_epoch":status["owner_epoch"],
        "version":status["admission"]["version"], "draining":draining});
    let put = axum::http::Request::builder()
        .method("PUT")
        .uri(MANAGEMENT)
        .header("content-type", "application/json")
        .body(Body::from(input.to_string()))
        .unwrap();
    router.oneshot(put).await.unwrap().status()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn drain_fences_new_admission_and_keeps_prior_receipts_and_read_access() {
    let (_file, profile) = profile();
    let h = harness(profile).await;
    let alice = h.login().await;
    let mut input = request(&h).await;
    let session = create_session(&h, &alice, &input).await;
    let before = admission(&h).await;
    let mut stale = before.clone();
    stale["repository"] = json!(Uuid::now_v7());
    assert_eq!(set_drain(&h, &stale, true).await, StatusCode::CONFLICT);
    assert_eq!(set_drain(&h, &before, true).await, StatusCode::NO_CONTENT);
    assert_eq!(set_drain(&h, &before, false).await, StatusCode::CONFLICT);
    assert_eq!(h.json(CAPS, &alice).await["disabled_reason"], "draining");
    assert_eq!(create_session(&h, &alice, &input).await, session);
    input["request_id"] = json!(Uuid::now_v7());
    let rejected = h.write(Method::POST, SESSIONS, &alice, input.clone()).await;
    assert_eq!(rejected.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(rejected.headers()["x-crab-write-outcome"], "rejected");
    let current = admission(&h).await;
    assert_eq!(current["admission"]["sessions"], 1);
    assert_eq!(set_drain(&h, &current, false).await, StatusCode::NO_CONTENT);
    assert_ne!(create_session(&h, &alice, &input).await, session);
    h.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Node 24 and pinned Pi dependencies"]
async fn pi_replays_sealed_turns_once_and_retires_their_private_pages() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (_file, mut profile) = profile();
    let mut exec = execution(listener.local_addr().unwrap().port());
    exec.input_microusd_per_million = 1000;
    profile.max_input_tokens = 200_000;
    profile.execution = Some(exec);
    let (tx, rx) = tokio::sync::mpsc::channel(16);
    let task = tokio::spawn(async move { axum::serve(listener, provider(tx)).await.unwrap() });
    let store = Arc::new(crate::tests::auth_state::DelayedAuth::default());
    // Make ambiguous replies reach the journal instead of a transport retry.
    let policy = crab_storage::RetryPolicy {
        max_attempts: 1,
        ..Default::default()
    };
    let storage = crab_storage::Store::with_retry(store.clone(), policy);
    let h = Harness::with_agent(profile, storage).await;
    let repo = h.server.repositories.values()[0].clone();
    let alice = h.login().await;
    let path = submit(&h, &alice, request(&h).await).await;
    let id = path.rsplit('/').next().unwrap().parse().unwrap();
    let first = page_path(&repo, id, 0);
    assert!(stream(&h, &alice, &path, 0).await.contains("completed"));

    // The object exists even though the first conditional PUT loses its reply.
    *store.fail_create_reply.lock().unwrap() = Some(first.clone());
    let send = |body| async {
        h.write(Method::POST, &format!("{path}/turns"), &alice, body)
            .await
            .status()
    };
    let revision = || async { h.json(&path, &alice).await["revision"].as_u64().unwrap() as usize };
    let mut after = revision().await;
    let mut original = Value::Null;
    for i in 0..5 {
        let prompt = format!("Private follow-up {i}. ").repeat(700);
        let turn = json!({"request_id":Uuid::now_v7(),"revision":after,"prompt":prompt});
        if i == 0 {
            original = turn.clone();
        }
        assert_eq!(send(turn).await, StatusCode::ACCEPTED);
        let events = stream(&h, &alice, &path, after).await;
        assert!(
            events.contains("The thread is there too."),
            "turn {i} did not finish"
        );
        after = revision().await;
    }
    assert!(store.fail_create_reply.lock().unwrap().is_none());
    assert_eq!(send(original.clone()).await, StatusCode::ACCEPTED);
    original["prompt"] = json!("different");
    assert_eq!(send(original).await, StatusCode::CONFLICT);
    assert_eq!(
        h.json(SESSIONS, &alice).await[0]["title"],
        "Find the needle"
    );
    assert_eq!(h.json(&path, &alice).await["usage"]["microusd"], 14);

    let _ = std::mem::take(&mut *store.requests.lock().unwrap());
    let mut cursor = 0;
    let mut starts = Vec::new();
    while cursor < after {
        starts.push(cursor);
        let page = h
            .json(&format!("{path}/events?after={cursor}"), &alice)
            .await;
        let events = page["events"].as_array().unwrap();
        assert!(!events.is_empty() && serde_json::to_vec(&page).unwrap().len() <= 32768);
        for event in events {
            cursor += 1;
            assert_eq!(event["seq"], cursor);
        }
        assert_eq!(page["next"], cursor);
        assert_eq!(page["last_seq"], after);
    }
    let cost = std::mem::take(&mut *store.requests.lock().unwrap());
    eprintln!("Archived transcript fixture {cost:?}");
    // Each response reads one archive object. The last one also carries
    // the remaining inline events under the same response limit.
    assert_eq!(starts.len(), 5);
    for start in &starts {
        repo.store
            .head(&page_path(&repo, id, *start))
            .await
            .unwrap();
    }
    assert!(
        cost.gets + cost.heads <= 256 && cost.lists <= 32 && cost.read_bytes <= 4 << 20,
        "{cost:?}"
    );
    let state = admission(&h).await;
    assert_eq!(state["admission"]["private_histories"], 1);
    assert_eq!(state["admission"]["occupied_slots"], 1);
    assert_eq!(set_drain(&h, &state, true).await, StatusCode::NO_CONTENT);
    let bytes = repo
        .store
        .get_with_etag_bounded(&first, 65536)
        .await
        .unwrap()
        .0;
    assert!(!bytes.windows(17).any(|w| w == b"Private follow-up"));
    repo.store
        .put_overwrite(&first, vec![0; bytes.len()].into())
        .await
        .unwrap();
    let response = h
        .http
        .get(format!("{}{path}/events?after=0", h.origin))
        .header("cookie", &alice)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let turn = json!({"request_id":Uuid::now_v7(),"revision":after,"prompt":"Continue"});
    assert_eq!(send(turn).await, StatusCode::ACCEPTED);
    let events = stream(&h, &alice, &path, after).await;
    assert!(events.contains("payload_unavailable"), "{events}");
    assert_eq!(rx.len(), 7);

    repo.store.put_overwrite(&first, bytes).await.unwrap();
    after = revision().await;
    let resume = json!({"request_id":Uuid::now_v7(),"revision":after});
    assert_eq!(
        h.write(Method::POST, &format!("{path}/resume"), &alice, resume)
            .await
            .status(),
        StatusCode::ACCEPTED
    );
    assert!(stream(&h, &alice, &path, after).await.contains("completed"));
    assert_eq!(rx.len(), 8);
    *store.fail_delete_reply.lock().unwrap() = Some(first.clone());
    assert_eq!(
        h.write(Method::DELETE, &path, &alice, json!({}))
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(h.json(SESSIONS, &alice).await, json!([]));
    // Retirement removes newest first, finishing with the first page.
    tokio::time::timeout(Duration::from_secs(20), async {
        while repo.store.head(&first).await.is_ok() {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    for start in &starts {
        assert!(matches!(
            repo.store.head(&page_path(&repo, id, *start)).await,
            Err(crab_storage::StorageError::NotFound { .. })
        ));
    }
    // The first delete was committed but not acknowledged. Capacity stays
    // charged until the retry observes the missing object.
    assert!(store.fail_delete_reply.lock().unwrap().is_none());
    let state = admission(&h).await;
    assert_eq!(state["admission"]["sessions"], 0);
    assert_eq!(state["admission"]["occupied_slots"], 1);
    tokio::time::timeout(Duration::from_secs(50), async {
        while admission(&h).await["admission"]["occupied_slots"] != 0 {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    })
    .await
    .unwrap();
    h.close().await;
    task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Node 24 and pinned Pi dependencies"]
async fn pi_develop_copies_only_the_authors_selected_archived_answer() {
    let (h, _file, task, cleanup, store) = develop_fixture(false).await;
    let alice = h.login().await;
    let mut input = request(&h).await;
    input["prompt"] = json!("Explain the repair");
    let ask = submit(&h, &alice, input.clone()).await;
    assert!(
        stream(&h, &alice, &ask, 0)
            .await
            .contains("regression test")
    );
    let first = h.json(&ask, &alice).await;
    let revision = first["revision"].as_u64().unwrap();
    // Seal two pages so reading the entire conversation would exceed the budget.
    let mut after = revision;
    for _ in 0..2 {
        let turn = json!({"request_id":Uuid::now_v7(),"revision":after,"prompt":"Private follow-up. ".repeat(700)});
        h.write(Method::POST, &format!("{ask}/turns"), &alice, turn)
            .await
            .error_for_status()
            .unwrap();
        assert!(
            stream(&h, &alice, &ask, after as usize)
                .await
                .contains("unrelated")
        );
        after = h.json(&ask, &alice).await["revision"].as_u64().unwrap();
    }
    assert_eq!(admission(&h).await["admission"]["private_histories"], 1);

    input["request_id"] = json!(Uuid::now_v7());
    input["mode"] = json!("develop");
    input["prompt"] = json!("Implement this repair");
    input["selection"] = json!({"kind":"answer","session":first["session_id"],"seq":revision-1});
    let send = |body| h.write(Method::POST, SESSIONS, &alice, body);
    for (field, value, status) in [
        ("mode", json!("ask"), StatusCode::BAD_REQUEST),
        ("branch", json!("refs/heads/other"), StatusCode::CONFLICT),
        ("expected_head", json!("1".repeat(40)), StatusCode::CONFLICT),
    ] {
        let mut other = input.clone();
        other[field] = value;
        assert_eq!(send(other).await.status(), status, "{field}");
    }
    for seq in [1, 2, revision] {
        let mut other = input.clone();
        other["selection"]["seq"] = json!(seq);
        assert_eq!(send(other).await.status(), StatusCode::CONFLICT);
    }
    *h.provider.mode.lock().await = "member".into();
    let bob = h.login().await;
    let mut members = h.server.repositories.values()[0].config.members.clone();
    members[1].access = crate::RepositoryAccess::Admin;
    h.server
        .catalog()
        .unwrap()
        .set_members("team", "private", members, true)
        .await
        .unwrap();
    assert_eq!(
        h.write(Method::POST, SESSIONS, &bob, input.clone())
            .await
            .status(),
        StatusCode::NOT_FOUND
    );

    let repo = h.server.repositories.values()[0].clone();
    let session = first["session_id"].as_str().unwrap().parse().unwrap();
    let page = page_path(&repo, session, 0);
    let prefix = page.parent().unwrap();
    store.meter_prefix(prefix.clone());
    store.reset();
    let preview = h
        .json(&format!("{ask}/events?after={}", revision - 2), &alice)
        .await;
    assert_eq!(preview["events"][0]["seq"], revision - 1);
    let develop = submit(&h, &alice, input.clone()).await;
    assert_ne!(ask, develop);
    let events = stream(&h, &alice, &develop, 0).await;
    assert!(
        events.contains("answer_context") && events.contains("Ready for review."),
        "{events}"
    );
    assert!(!events.contains("unrelated") && !events.contains("Private follow-up"));
    // One GET each for preview, admission and the worker's authorized copy.
    let reads = store
        .requests()
        .into_iter()
        .map(|r| r.location)
        .filter(|path| path.starts_with(prefix.as_ref()))
        .collect::<Vec<_>>();
    assert_eq!(reads, [page.as_ref(); 3]);
    eprintln!(
        "Selected answer: {} bytes across three reads",
        store.metered_response_bytes()
    );
    assert!((1..=3 * (63 * 1024 + 40)).contains(&store.metered_response_bytes()));
    assert_eq!(h.json(&ask, &alice).await["usage"]["microusd"], 6);
    let child = h.json(&develop, &alice).await;
    assert_eq!(child["usage"]["microusd"], 8);
    let mut nested = input.clone();
    nested["request_id"] = json!(Uuid::now_v7());
    nested["selection"]["session"] = child["session_id"].clone();
    nested["selection"]["seq"] = json!(child["revision"].as_u64().unwrap() - 1);
    assert_eq!(send(nested).await.status(), StatusCode::CONFLICT);
    h.write(Method::DELETE, &ask, &alice, json!({}))
        .await
        .error_for_status()
        .unwrap();
    assert_eq!(submit(&h, &alice, input.clone()).await, develop);
    input["request_id"] = json!(Uuid::now_v7());
    assert_eq!(send(input).await.status(), StatusCode::NOT_FOUND);
    h.close().await;
    cleanup.await.unwrap().unwrap();
    task.abort();
}
