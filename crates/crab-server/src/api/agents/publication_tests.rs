use super::*;

const REPO: &str = "/api/repos/team/private";
const PULL: &str = "/api/repos/team/private/pulls/1";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Node 24, pinned Pi dependencies, built UI and Playwright Chromium"]
async fn pi_undo_clears_the_diff_and_rejects_both_old_and_empty_approvals() {
    let (h, _file, task, cleanup, store) = develop_fixture(false).await;
    let repo = h.server.repositories.values()[0].clone();
    let alice = h.login().await;
    let mut input = request(&h).await;
    input["mode"] = json!("develop");
    input["prompt"] = json!("Repair and reconsider");
    let head = input["expected_head"].clone();
    let path = submit(&h, &alice, input).await;
    assert!(
        stream(&h, &alice, &path, 0)
            .await
            .contains("Ready for review.")
    );
    let changes = format!("{path}/changes");
    let first = h.json(&changes, &alice).await;
    assert_eq!(first["file_count"], 2);
    store.reset();
    let passed = browser(&h, "undo").await;
    let requests = store.request_count();
    let bytes = store.response_bytes();
    eprintln!(
        "Undo {requests} requests, {:?}, {} PUT, {} COPY, {} multipart starts, {bytes} bytes",
        store.counts(),
        store.put_requests(),
        store.copy_requests(),
        store.multipart_starts()
    );
    let latest = h.json(&changes, &alice).await;
    assert_eq!(latest["workspace_revision"], 2);
    assert_eq!(latest["files"], json!([]));
    assert_eq!(latest["file_count"], 0);
    assert!(latest["proposal"].is_null());
    for review in [&first, &latest] {
        let approval = json!({"request_id":Uuid::now_v7(),"revision":review["revision"],"digest":review["digest"]});
        assert_eq!(
            h.write(Method::POST, &format!("{path}/publish"), &alice, approval)
                .await
                .status(),
            StatusCode::CONFLICT
        );
    }
    let branch = format!("refs/heads/{}", first["branch"].as_str().unwrap());
    assert!(repo.ref_oid(&branch).await.unwrap().is_none());
    assert_eq!(
        repo.ref_oid("refs/heads/main")
            .await
            .unwrap()
            .unwrap()
            .as_str(),
        head
    );
    assert!(
        h.json(&format!("{REPO}/pulls"), &alice).await["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    h.close().await;
    cleanup.await.unwrap().unwrap();
    task.abort();
    assert!(passed);
    assert!(requests <= 4096 && bytes <= 16 << 20);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Node 24, pinned Pi dependencies, built UI and Playwright Chromium"]
async fn pi_restarts_stale_reviews_without_reusing_approval_or_overwriting_a_branch() {
    for occupied in [false, true] {
        let (h, _file, task, cleanup, store) = develop_fixture(false).await;
        let repo = h.server.repositories.values()[0].clone();
        let alice = h.login().await;
        let mut input = request(&h).await;
        let source = "refs/heads/release/next";
        let asset = b"first\nneedle and thread\nlast\n";
        let history = git::history_with_entries(&[
            ("asset", 0o100644, asset),
            ("guide.md", 0o100644, b"Original guidance.\n"),
        ]);
        let head = publish_branch(&repo, source, history).await;
        input["selection"] = json!({"kind":"file","path":"guide.md","start":1,"end":1});
        input["mode"] = json!("develop");
        input["branch"] = json!(source);
        input["expected_head"] = json!(head);
        let path = submit(&h, &alice, input).await;
        let events = stream(&h, &alice, &path, 0).await;
        assert!(events.contains("Ready for review."));
        assert!(events.contains("file_context") && events.contains("Original guidance."));
        let changes = format!("{path}/changes");
        let review = h.json(&changes, &alice).await;
        assert_eq!(review["branch_exists"], false);
        let target = format!("refs/heads/{}", review["branch"].as_str().unwrap());
        let changed = if occupied { target.as_str() } else { source };
        let history = git::history_with_entries(&[
            ("asset", 0o100644, asset),
            ("guide.md", 0o100644, b"Replacement guidance.\n"),
        ]);
        let current = publish_branch(&repo, changed, history).await;
        let approval = json!({"request_id":Uuid::now_v7(),"revision":review["revision"],"digest":review["digest"]});
        let endpoint = format!("{path}/publish");
        assert_eq!(
            h.write(Method::POST, &endpoint, &alice, approval.clone())
                .await
                .status(),
            StatusCode::CONFLICT
        );
        let checked = h
            .write(Method::POST, &format!("{endpoint}/check"), &alice, approval)
            .await
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(checked, json!({"commit":null,"pull":null}));
        let stale = h.json(&changes, &alice).await;
        assert_eq!(stale["branch_exists"], occupied);
        let expected = if occupied { &head } else { &current };
        assert_eq!(stale["current_head"], expected.as_str());
        assert!(stale["request_id"].is_null());
        assert_eq!(stale["digest"], review["digest"]);
        store.reset();
        let passed = browser(&h, if occupied { "occupied" } else { "moved" }).await;
        let requests = store.request_count();
        let bytes = store.response_bytes();
        eprintln!(
            "Fresh Develop occupied={occupied} {requests} requests, {:?}, {bytes} bytes",
            store.counts()
        );
        let sessions = h.json(SESSIONS, &alice).await;
        assert!(h.json(&changes, &alice).await["request_id"].is_null());
        assert_eq!(
            repo.ref_oid(changed).await.unwrap().as_ref(),
            Some(&current)
        );
        assert_eq!(repo.ref_oid(&target).await.unwrap().is_some(), occupied);
        assert!(
            h.json(&format!("{REPO}/pulls"), &alice).await["items"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        h.close().await;
        cleanup.await.unwrap().unwrap();
        task.abort();
        assert!(passed);
        assert_eq!(sessions.as_array().unwrap().len(), 2);
        assert!(requests <= 4096 && bytes <= 16 << 20);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Node 24 and pinned Pi dependencies"]
async fn pi_recovers_each_publication_effect_without_rebinding_a_changed_base() {
    for (lost, inspect) in [
        (Effect::Branch, false),
        (Effect::Draft, false),
        (Effect::Branch, true),
        (Effect::Draft, true),
    ] {
        let (h, _file, task, cleanup, store) = develop_fixture(false).await;
        let alice = h.login().await;
        let mut input = request(&h).await;
        input["mode"] = json!("develop");
        let path = submit(&h, &alice, input.clone()).await;
        let events = stream(&h, &alice, &path, 0).await;
        assert!(events.contains("Ready for review."), "{events}");
        let changes = format!("{path}/changes");
        let review = h.json(&changes, &alice).await;
        let id = Uuid::now_v7();
        let approval =
            json!({"request_id":id,"revision":review["revision"],"digest":review["digest"]});
        let endpoint = format!("{path}/publish");
        let approve = async || {
            h.write(Method::POST, &endpoint, &alice, approval.clone())
                .await
        };
        let check = async |input: Value| {
            h.write(Method::POST, &format!("{endpoint}/check"), &alice, input)
                .await
        };
        assert_eq!(
            check(approval.clone())
                .await
                .error_for_status()
                .unwrap()
                .json::<Value>()
                .await
                .unwrap(),
            json!({"commit":null,"pull":null})
        );
        assert!(h.json(&changes, &alice).await["request_id"].is_null());
        let repo = h.server.repositories.values()[0].clone();
        lose_next(repo.id, lost);
        assert_eq!(approve().await.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(!LOSE.lock().unwrap().contains_key(&repo.id));
        let branch = format!("refs/heads/{}", review["branch"].as_str().unwrap());
        let commit = repo.ref_oid(&branch).await.unwrap().unwrap();
        let partial = h.json(&changes, &alice).await;
        assert_eq!(partial["request_id"], json!(id));
        assert_eq!(partial["commit"].is_null(), lost == Effect::Branch);
        assert!(partial["pull"].is_null());
        if lost == Effect::Draft {
            assert_eq!(h.json(PULL, &alice).await["head_oid"], commit);
        }

        let moved = publish(&repo, b"changed base\n").await;
        if inspect {
            let mut wrong = approval.clone();
            wrong["request_id"] = json!(Uuid::now_v7());
            assert_eq!(check(wrong).await.status(), StatusCode::CONFLICT);
            for _ in 0..2 {
                store.reset();
                let receipt = check(approval.clone())
                    .await
                    .error_for_status()
                    .unwrap()
                    .json::<Value>()
                    .await
                    .unwrap();
                assert_eq!(receipt["commit"], commit);
                assert_eq!(
                    receipt["pull"],
                    if lost == Effect::Draft {
                        json!(1)
                    } else {
                        Value::Null
                    }
                );
                eprintln!(
                    "Check publication: {:?}, {} bytes",
                    store.counts(),
                    store.response_bytes()
                );
                assert!(store.request_count() <= 256 && store.response_bytes() <= 4 << 20);
            }
            let saved = h.json(&changes, &alice).await;
            assert_eq!(saved["commit"], commit);
            assert_eq!(saved["pull"].is_null(), lost == Effect::Branch);
        }
        for _ in 0..2 {
            let retry = approve().await;
            if lost == Effect::Branch {
                assert_eq!(retry.status(), StatusCode::CONFLICT);
                assert_eq!(
                    retry.json::<Value>().await.unwrap()["error"]["code"],
                    "comparison_changed"
                );
            } else {
                assert_eq!(retry.status(), StatusCode::OK);
                assert_eq!(
                    retry.json::<Value>().await.unwrap(),
                    json!({"commit":commit,"pull":1})
                );
            }
        }
        let saved = h.json(&changes, &alice).await;
        assert_eq!(saved["commit"], commit);
        assert_eq!(saved["current_head"], moved);
        assert_eq!(saved["pull"].is_null(), lost == Effect::Branch);
        assert_eq!(repo.ref_oid(&branch).await.unwrap().as_ref(), Some(&commit));
        let pulls = h.json(&format!("{REPO}/pulls"), &alice).await;
        assert_eq!(
            pulls["items"].as_array().unwrap().len(),
            usize::from(lost == Effect::Draft)
        );
        if inspect && lost == Effect::Branch {
            let rejected = check(approval.clone()).await;
            assert_eq!(rejected.status(), StatusCode::CONFLICT);
            assert_eq!(
                rejected.json::<Value>().await.unwrap()["error"]["code"],
                "comparison_changed"
            );
        }
        // Checking a receipt, retrying the same approval and receiving a
        // durable rejection must not report another lost write.
        let report = agent_metrics(&h.server).await;
        assert_writes(&report, lost);
        // A durable draft rejection is final too. Retirement must not
        // require waiting out the session after a confirmed partial result.
        assert_eq!(
            h.write(Method::DELETE, &path, &alice, json!({}))
                .await
                .status(),
            StatusCode::NO_CONTENT
        );
        assert_eq!(repo.ref_oid(&branch).await.unwrap(), Some(commit));
        h.close().await;
        cleanup.await.unwrap().unwrap();
        task.abort();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Node 24 and pinned Pi dependencies"]
async fn pi_draft_requires_an_independent_check_on_the_published_commit() {
    let (h, _file, task, cleanup, _) = develop_fixture(false).await;
    let alice = h.login().await;
    let mut input = request(&h).await;
    input["mode"] = json!("develop");
    let path = submit(&h, &alice, input.clone()).await;
    assert!(
        stream(&h, &alice, &path, 0)
            .await
            .contains("Ready for review.")
    );
    let review = h.json(&format!("{path}/changes"), &alice).await;
    let approval = json!({"request_id":Uuid::now_v7(),"revision":review["revision"],"digest":review["digest"]});
    let result = h
        .write(Method::POST, &format!("{path}/publish"), &alice, approval)
        .await
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(result["pull"], 1);
    h.write(Method::PUT, &format!("{REPO}/settings/branch-protections"), &alice,
        json!({"expected_version":0,"rules":[{"branch":"main","required_approvals":0,"required_checks":["ci"]}]}))
        .await.error_for_status().unwrap();
    let ready = h
        .write(
            Method::PUT,
            &format!("{PULL}/readiness"),
            &alice,
            json!({"version":1,"draft":false}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let base = input["expected_head"].as_str().unwrap();
    let head = result["commit"].as_str().unwrap();
    let report = async |oid: &str, state: &str| {
        h.write(
            Method::POST,
            &format!("{REPO}/statuses/{oid}"),
            &alice,
            json!({"request_id":Uuid::now_v7(),"context":"ci","state":state}),
        )
        .await
        .error_for_status()
        .unwrap();
    };
    report(base, "success").await;
    report(head, "failure").await;
    let blocked = h.json(PULL, &alice).await;
    assert_eq!(blocked["merge_requirements"]["checks_satisfied"], false);
    let request = json!({"request_id":Uuid::now_v7(),"version":ready["version"],"method":"fast_forward","base_oid":base,"head_oid":head});
    let merge = h
        .write(Method::POST, &format!("{PULL}/merge"), &alice, request)
        .await;
    assert_eq!(merge.status(), StatusCode::CONFLICT);
    assert_eq!(
        merge.json::<Value>().await.unwrap()["error"]["code"],
        "merge_blocked"
    );
    report(head, "success").await;
    let checked = h.json(PULL, &alice).await;
    assert_eq!(checked["merge_requirements"]["checks_satisfied"], true);
    assert_eq!(checked["can_merge"], true);
    h.close().await;
    cleanup.await.unwrap().unwrap();
    task.abort();
}
