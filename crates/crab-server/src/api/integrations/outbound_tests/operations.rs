use super::*;

const ROOT: &str = "/api/repos/team/private";

async fn write(h: &Harness, cookie: &str, method: Method, path: &str, body: Value) -> Value {
    let response = h.write(method, path, cookie, body).await;
    let status = response.status();
    let bytes = response.bytes().await.unwrap();
    assert!(
        status.is_success(),
        "{path}: {status}: {}",
        String::from_utf8_lossy(&bytes)
    );
    if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    }
}

#[tokio::test]
async fn operation_filters_validate_and_deliver_native_metadata_without_replay_duplicates() {
    let (endpoint, received, target) = receiver(false).await;
    let h = Harness::with_webhook_receivers([], None).await;
    let alice = h.login().await;
    let initial = h.json(PATH, &alice).await;
    assert_eq!(initial["event_types"].as_array().unwrap().len(), 15);
    let id = Uuid::now_v7();
    let mut configure = json!({
        "kind":"create","id":id,"url":endpoint.as_str(),"active":true,
        "push":false,"pull_request":false,"issues":true,"label":true,"milestone":true,
        "operations":{"issues":["labeled","unlabeled","milestoned","demilestoned","closed"],"label":["created","deleted"]}
    });
    for invalid in [
        json!({"issues":[]}),
        json!({"issues":["imaginary"]}),
        json!({"push":["created"]}),
        json!({"release":["created"]}),
        json!({"imaginary":["created"]}),
    ] {
        configure["operations"] = invalid;
        assert_eq!(
            h.write(Method::POST, PATH, &alice, configure.clone())
                .await
                .status(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(h.json(PATH, &alice).await["destinations"], json!([]));
    }
    configure["operations"] = json!({"issues":["labeled","unlabeled","milestoned","demilestoned","closed"],"label":["created","deleted"]});
    let credentials = write(&h, &alice, Method::POST, PATH, configure).await;
    let label_input =
        json!({"request_id":Uuid::now_v7(),"name":"delivery","color":"ffffff","description":null});
    let labels = format!("{ROOT}/labels");
    let label = write(&h, &alice, Method::POST, &labels, label_input.clone()).await;
    write(&h, &alice, Method::POST, &labels, label_input).await;
    let label_id = label["id"].as_u64().unwrap();
    let label_path = format!("{labels}/{label_id}");
    write(
        &h,
        &alice,
        Method::PATCH,
        &label_path,
        json!({"version":1,"name":"delivery/edited","color":"b60205","description":null}),
    )
    .await;
    let issues = format!("{ROOT}/issues");
    write(
        &h,
        &alice,
        Method::POST,
        &issues,
        json!({"request_id":Uuid::now_v7(),"title":"Metadata delivery","body":""}),
    )
    .await;
    for (version, ids) in [(1, vec![label_id]), (2, vec![label_id]), (3, vec![])] {
        write(
            &h,
            &alice,
            Method::PATCH,
            &format!("{issues}/1"),
            json!({"version":version,"label_ids":ids}),
        )
        .await;
    }
    let milestone = json!({"request_id":Uuid::now_v7(),"title":"Delivery milestone","description":"","due_on":null});
    let milestones = format!("{ROOT}/milestones");
    write(&h, &alice, Method::POST, &milestones, milestone.clone()).await;
    write(&h, &alice, Method::POST, &milestones, milestone).await;
    for (version, selected) in [(0, json!(1)), (1, json!(1)), (1, Value::Null)] {
        write(
            &h,
            &alice,
            Method::PUT,
            &format!("{issues}/1/milestone"),
            json!({"version":version,"milestone":selected}),
        )
        .await;
    }
    // Assignment progress advances the milestone version without a definition edit.
    write(&h,&alice,Method::PATCH,&format!("{milestones}/1"),json!({"version":3,"title":"Delivery milestone","description":"","due_on":null,"state":"closed"})).await;
    for (version, title, state) in [
        (4, "Edited milestone", "closed"),
        (5, "Edited milestone", "open"),
        (6, "Edited milestone", "open"),
    ] {
        write(
            &h,
            &alice,
            Method::PATCH,
            &format!("{milestones}/1"),
            json!({"version":version,"title":title,"description":"","due_on":null,"state":state}),
        )
        .await;
    }
    write(
        &h,
        &alice,
        Method::PATCH,
        &format!("{issues}/1"),
        json!({"version":4,"state":"closed"}),
    )
    .await;
    for _ in 0..2 {
        write(
            &h,
            &alice,
            Method::DELETE,
            &label_path,
            json!({"version":2}),
        )
        .await;
    }
    // A worker sweep sends at most eight deliveries to one receiver.
    drain(&h).await;
    drain(&h).await;
    let rows = received.lock().await.clone();
    let mut actual = Vec::new();
    for row in &rows {
        let mut mac =
            Hmac::<Sha256>::new_from_slice(credentials["secret"].as_str().unwrap().as_bytes())
                .unwrap();
        mac.update(&row.body);
        assert_eq!(
            row.signature,
            format!(
                "sha256={}",
                blake3::Hash::from_bytes(mac.finalize().into_bytes().into())
            )
        );
        let payload: Value = serde_json::from_slice(&row.body).unwrap();
        assert_eq!(payload["delivery"], json!(row.id));
        actual.push((
            row.event.clone(),
            payload["data"]["action"].as_str().unwrap().to_owned(),
        ));
    }
    actual.sort();
    let mut expected = [
        ("label", "created"),
        ("label", "deleted"),
        ("issues", "labeled"),
        ("issues", "unlabeled"),
        ("issues", "milestoned"),
        ("issues", "demilestoned"),
        ("issues", "closed"),
        ("milestone", "created"),
        ("milestone", "closed"),
        ("milestone", "edited"),
        ("milestone", "opened"),
    ]
    .map(|(family, action)| (family.to_owned(), action.to_owned()));
    expected.sort();
    assert_eq!(actual, expected);
    let slot = format!(
        "{PATH}?destination={}",
        credentials["destination"].as_str().unwrap()
    );
    let saved = h.json(&slot, &alice).await;
    assert_eq!(
        saved["subscription"]["operations"],
        json!({"issues":["closed","demilestoned","labeled","milestoned","unlabeled"],"label":["created","deleted"]})
    );
    assert!(
        saved["deliveries"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["status"] == "delivered")
    );
    h.close().await;
    target.abort();
    let _ = target.await;
}

#[tokio::test]
async fn releases_assets_statuses_and_checks_deliver_committed_operations() {
    let (endpoint, received, target) = receiver(false).await;
    let h = Harness::with_webhook_receivers([], None).await;
    let alice = h.login().await;
    let credentials=write(&h,&alice,Method::POST,PATH,json!({"kind":"create","id":Uuid::now_v7(),"url":endpoint.as_str(),"active":true,"push":false,"pull_request":false,"release":true,"release_asset":true,"status":true,"check_run":true,"operations":{"status":["success"],"check_run":["completed"]}})).await;
    let head = stock_push(&h, &alice).await;
    for state in ["pending", "success"] {
        let request = json!({"request_id":Uuid::now_v7(),"context":"ci/delivery","state":state});
        let path = format!("{ROOT}/statuses/{head}");
        write(&h, &alice, Method::POST, &path, request.clone()).await;
        write(&h, &alice, Method::POST, &path, request).await;
    }
    let checks = format!("{ROOT}/check-runs");
    let check = json!({"request_id":Uuid::now_v7(),"head_sha":head,"name":"ci/delivery","status":"queued","conclusion":null,"details_url":null,"output":{"title":"Delivery","summary":"Waiting"}});
    let created = write(&h, &alice, Method::POST, &checks, check.clone()).await;
    write(&h, &alice, Method::POST, &checks, check).await;
    let check_path = format!("{ROOT}/commits/{head}/check-runs/{}", created["id"]);
    for (version, status, conclusion) in [
        (1, "in_progress", Value::Null),
        (2, "completed", json!("success")),
    ] {
        let edit = json!({"request_id":Uuid::now_v7(),"version":version,"status":status,"conclusion":conclusion,"details_url":null,"output":{"title":"Delivery","summary":"Checked"}});
        write(&h, &alice, Method::PATCH, &check_path, edit.clone()).await;
        write(&h, &alice, Method::PATCH, &check_path, edit).await;
    }
    let releases = format!("{ROOT}/releases");
    let release = json!({"request_id":Uuid::now_v7(),"tag_name":"v-delivery","target_oid":head,"title":"Delivery release","body":"Release notes","prerelease":false,"draft":true});
    write(&h, &alice, Method::POST, &releases, release.clone()).await;
    write(&h, &alice, Method::POST, &releases, release).await;
    let release_path = format!("{releases}/1");
    write(&h,&alice,Method::PATCH,&release_path,json!({"version":1,"title":"Delivery release","body":"Release notes","prerelease":false,"draft":false})).await;
    let asset_id = Uuid::now_v7();
    let session = h.json("/api/session", &alice).await;
    for _ in 0..2 {
        h.http
            .post(format!(
                "{}{release_path}/assets?request_id={asset_id}&name=delivery.txt&version=2&size=17&sha256=b9326a10a05449bdd600da96041f0cd9003f96c8c721a34d31417542aa6cc0a0",
                h.origin
            ))
            .header(axum::http::header::COOKIE, &alice)
            .header(axum::http::header::ORIGIN, &h.origin)
            .header("x-csrf-token", session["csrf"].as_str().unwrap())
            .header(
                "x-crab-repository-id",
                h.server.repositories.values()[0].id.to_string(),
            )
            .header(axum::http::header::CONTENT_TYPE, "text/plain")
            .body("delivery artifact")
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
    }
    write(
        &h,
        &alice,
        Method::DELETE,
        &format!("{release_path}/assets/{asset_id}"),
        json!({"version":3}),
    )
    .await;
    write(&h,&alice,Method::PATCH,&release_path,json!({"version":4,"title":"Delivery release","body":"Release notes","prerelease":false,"draft":true})).await;
    write(&h,&alice,Method::PATCH,&release_path,json!({"version":5,"title":"Edited draft","body":"Release notes","prerelease":false,"draft":true})).await;
    for _ in 0..2 {
        write(
            &h,
            &alice,
            Method::DELETE,
            &release_path,
            json!({"version":6}),
        )
        .await;
    }
    let direct_check = json!({"request_id":Uuid::now_v7(),"head_sha":head,"name":"ci/direct","status":"completed","conclusion":"success","details_url":null,"output":{"title":"Direct result","summary":"Completed"}});
    for _ in 0..2 {
        write(&h, &alice, Method::POST, &checks, direct_check.clone()).await;
    }
    let direct_release = json!({"request_id":Uuid::now_v7(),"tag_name":"v-delivery-direct","target_oid":head,"title":"Published directly","body":"","prerelease":false,"draft":false});
    for _ in 0..2 {
        write(&h, &alice, Method::POST, &releases, direct_release.clone()).await;
    }
    // A worker sweep sends at most eight deliveries to one receiver.
    drain(&h).await;
    drain(&h).await;
    let rows = received.lock().await.clone();
    let mut actual = Vec::new();
    for row in &rows {
        let mut mac =
            Hmac::<Sha256>::new_from_slice(credentials["secret"].as_str().unwrap().as_bytes())
                .unwrap();
        mac.update(&row.body);
        assert_eq!(
            row.signature,
            format!(
                "sha256={}",
                blake3::Hash::from_bytes(mac.finalize().into_bytes().into())
            )
        );
        let body: Value = serde_json::from_slice(&row.body).unwrap();
        let data = &body["data"];
        actual.push((
            row.event.clone(),
            data["action"]
                .as_str()
                .or_else(|| data["state"].as_str())
                .unwrap()
                .to_owned(),
        ));
        if row.event == "check_run" {
            assert_eq!(
                (data["oid"].clone(), data["conclusion"].clone()),
                (json!(head), json!("success"))
            );
        }
        if row.event == "release_asset" {
            assert_eq!(
                (data["asset"].clone(), data["size"].clone()),
                (json!(asset_id), json!(17))
            );
        }
    }
    actual.sort();
    let mut expected = [
        ("status", "success"),
        ("check_run", "completed"),
        ("check_run", "completed"),
        ("release", "created"),
        ("release", "created"),
        ("release", "published"),
        ("release", "edited"),
        ("release", "published"),
        ("release", "unpublished"),
        ("release", "deleted"),
        ("release_asset", "created"),
        ("release_asset", "deleted"),
    ]
    .map(|(family, action)| (family.to_owned(), action.to_owned()));
    expected.sort();
    assert_eq!(actual, expected);
    h.close().await;
    target.abort();
    let _ = target.await;
}

#[tokio::test]
async fn private_review_drafts_are_silent_until_inline_comments_publish() {
    let (endpoint, received, target) = receiver(false).await;
    let h = Harness::with_webhook_receivers([], None).await;
    let alice = h.login().await;
    write(&h,&alice,Method::POST,PATH,json!({"kind":"create","id":Uuid::now_v7(),"url":endpoint.as_str(),"active":true,"push":false,"pull_request":false,"pull_request_review_comment":true,"pull_request_review_thread":true})).await;
    let head = stock_push(&h, &alice).await;
    open(&h,&alice,&json!({"request_id":Uuid::now_v7(),"title":"Inline delivery","body":"","base_ref":"refs/heads/main","head_ref":"refs/heads/feature"})).await;
    let comparison = h
        .json(
            &format!("{ROOT}/changes?base=refs/heads/main&rev=refs/heads/feature&merge_base=true"),
            &alice,
        )
        .await;
    let pull = format!("{ROOT}/pulls/1");
    let draft = format!("{pull}/pending-review");
    let version = Uuid::now_v7();
    write(&h,&alice,Method::PUT,&draft,json!({
        "expected":null,"request_id":version,"edit":{"action":"save","comment":{
            "request_id":version,"body":"Private inline draft","path_hex":comparison["changes"][0]["path_hex"],
            "base_oid":comparison["base"],"head_oid":head,"side":"new","start_line":2,"end_line":2
        }}
    })).await;
    drain(&h).await;
    assert!(received.lock().await.is_empty());
    let publish = json!({"request_id":Uuid::now_v7(),"expected":version,"body":"Public summary","state":"commented"});
    for _ in 0..2 {
        write(
            &h,
            &alice,
            Method::POST,
            &format!("{draft}/submit"),
            publish.clone(),
        )
        .await;
    }
    let thread = format!("{pull}/threads/1");
    write(
        &h,
        &alice,
        Method::PATCH,
        &thread,
        json!({"version":1,"body":"Public inline edit"}),
    )
    .await;
    let replies = format!("{thread}/replies");
    let reply = json!({"request_id":Uuid::now_v7(),"body":"Public reply"});
    for _ in 0..2 {
        write(&h, &alice, Method::POST, &replies, reply.clone()).await;
    }
    write(
        &h,
        &alice,
        Method::PATCH,
        &format!("{replies}/1"),
        json!({"version":1,"body":"Edited reply"}),
    )
    .await;
    for (version, resolved) in [(2, true), (3, false)] {
        write(
            &h,
            &alice,
            Method::PATCH,
            &thread,
            json!({"version":version,"resolved":resolved}),
        )
        .await;
    }
    drain(&h).await;
    let rows = received.lock().await.clone();
    let actual = rows
        .iter()
        .map(|row| {
            let body: Value = serde_json::from_slice(&row.body).unwrap();
            assert_eq!(body["data"]["thread"], 1);
            assert!(!String::from_utf8_lossy(&row.body).contains("Private inline draft"));
            (
                row.event.clone(),
                body["data"]["action"].as_str().unwrap().to_owned(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        actual,
        [
            ("pull_request_review_comment", "created"),
            ("pull_request_review_comment", "edited"),
            ("pull_request_review_comment", "created"),
            ("pull_request_review_comment", "edited"),
            ("pull_request_review_thread", "resolved"),
            ("pull_request_review_thread", "unresolved")
        ]
        .map(|(family, action)| (family.to_owned(), action.to_owned()))
    );
    h.close().await;
    target.abort();
    let _ = target.await;
}

#[tokio::test]
async fn ref_kind_and_pull_synchronization_filters_share_the_queue_boundary() {
    let (endpoint, received, target) = receiver(false).await;
    let h = Harness::with_webhook_receivers([], None).await;
    let alice = h.login().await;
    let credentials=write(&h,&alice,Method::POST,PATH,json!({"kind":"create","id":Uuid::now_v7(),"url":endpoint.as_str(),"active":true,"push":false,"pull_request":true,"create":true,"operations":{"create":["tag"],"pull_request":["opened"]}})).await;
    stock_push(&h, &alice).await;
    open(&h,&alice,&json!({"request_id":Uuid::now_v7(),"title":"Filtered synchronization","body":"","base_ref":"refs/heads/main","head_ref":"refs/heads/feature"})).await;
    let checkout = checkout_feature(&h, &alice).await;
    git::success(checkout.path(), &["config", "user.name", "Webhook test"]).await;
    git::success(
        checkout.path(),
        &["config", "user.email", "webhook@example.test"],
    )
    .await;
    git::success(
        checkout.path(),
        &["commit", "--allow-empty", "-m", "Advance filtered head"],
    )
    .await;
    git::success(
        checkout.path(),
        &[
            "push",
            "origin",
            "HEAD:refs/heads/feature",
            "HEAD:refs/tags/v-filtered",
        ],
    )
    .await;
    drain(&h).await;
    let rows = received.lock().await.clone();
    assert_eq!(
        rows.iter()
            .map(|row| row.event.as_str())
            .collect::<Vec<_>>(),
        ["pull_request", "create"]
    );
    let tag: Value = serde_json::from_slice(&rows[1].body).unwrap();
    assert_eq!(tag["data"], json!({"ref":"v-filtered","ref_type":"tag"}));
    let slot = format!(
        "{PATH}?destination={}",
        credentials["destination"].as_str().unwrap()
    );
    let saved = h.json(&slot, &alice).await;
    assert_eq!(saved["deliveries"].as_array().unwrap().len(), 2);
    h.close().await;
    target.abort();
    let _ = target.await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires agent-browser and the embedded UI with native Cells"]
async fn native_browser_selects_one_issue_operation_and_sees_only_its_signed_delivery() {
    let (endpoint, received, target) = receiver(false).await;
    let h = Harness::with_webhook_receivers([endpoint], None).await;
    let alice = h.login().await;
    let browser = Browser::new("webhook-operations");
    browser
        .run(&[
            "open",
            &format!("{}/team/private/settings/webhooks", h.origin),
        ])
        .await;
    browser.sign_in().await;
    browser.run(&["wait", "--text", "Enable webhook"]).await;
    for name in ["Git pushes", "Pull requests", "Issues"] {
        browser
            .run(&[
                "find", "role", "checkbox", "click", "--name", name, "--exact",
            ])
            .await;
    }
    browser
        .choose_select(
            "[role=combobox][aria-label='Issues: changes to send']",
            "selected",
        )
        .await;
    browser
        .run(&["wait", "--text", "Removed from milestone"])
        .await;
    browser
        .run(&["wait", "--text", "The issue is removed from its milestone."])
        .await;
    browser
        .run(&[
            "find",
            "role",
            "button",
            "click",
            "--name",
            "Issues: clear selection",
            "--exact",
        ])
        .await;
    browser
        .run(&[
            "find", "role", "checkbox", "click", "--name", "Closed", "--exact",
        ])
        .await;
    browser
        .run(&[
            "find",
            "role",
            "button",
            "click",
            "--name",
            "Enable webhook",
            "--exact",
        ])
        .await;
    browser.run(&["wait", "--text", "Hide secret"]).await;
    let saved = h.json(PATH, &alice).await;
    assert_eq!(
        saved["subscription"]["operations"],
        json!({"issues":["closed"]})
    );
    write(
        &h,
        &alice,
        Method::POST,
        &format!("{ROOT}/issues"),
        json!({"request_id":Uuid::now_v7(),"title":"Close for delivery","body":""}),
    )
    .await;
    drain(&h).await;
    assert!(received.lock().await.is_empty());
    write(
        &h,
        &alice,
        Method::PATCH,
        &format!("{ROOT}/issues/1"),
        json!({"version":1,"state":"closed"}),
    )
    .await;
    drain(&h).await;
    let rows = received.lock().await.clone();
    assert_eq!(rows.len(), 1);
    let secret = saved["subscription"]["id"].as_str().unwrap();
    let repo = h.server.repositories.values()[0].id;
    let key =
        crate::server::webhooks::secret(&h.server, repo, Uuid::parse_str(secret).unwrap()).unwrap();
    let mut mac = Hmac::<Sha256>::new_from_slice(key.as_bytes()).unwrap();
    mac.update(&rows[0].body);
    assert_eq!(
        rows[0].signature,
        format!(
            "sha256={}",
            blake3::Hash::from_bytes(mac.finalize().into_bytes().into())
        )
    );
    browser
        .run(&[
            "find",
            "role",
            "button",
            "click",
            "--name",
            "Refresh deliveries",
            "--exact",
        ])
        .await;
    browser.run(&["wait", "--text", "Issue · Closed"]).await;
    let snapshot = browser.run(&["snapshot"]).await;
    assert!(snapshot.contains("Delivered"));
    browser.run(&["close"]).await;
    h.close().await;
    target.abort();
    let _ = target.await;
}
