use super::*;

#[tokio::test]
async fn ref_events_are_independent_and_bind_exact_committed_branch_and_tag_changes() {
    let (created_url, created, created_target) = receiver(false).await;
    let (deleted_url, deleted, deleted_target) = receiver(false).await;
    let paths = [&created_url, &deleted_url].map(|url| {
        format!(
            "{PATH}?destination={}",
            crate::server::webhooks::destination(url)
        )
    });
    let h = Harness::with_webhook_receivers([created_url, deleted_url], None).await;
    let alice = h.login().await;
    let mut secrets = Vec::new();
    for (index, path) in paths.iter().enumerate() {
        let result: Value = h
            .write(
                Method::POST,
                path,
                &alice,
                json!({
                    "kind":"configure", "id":Uuid::now_v7(), "expected":null,
                    "push":false, "pull_request":false, "create":index == 0, "delete":index == 1,
                }),
            )
            .await
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        secrets.push(result["secret"].as_str().unwrap().to_owned());
    }
    let repo = &h.server.repositories.values()[0];
    let uncommitted = crab_git::receive_plan::RefUpdate {
        name: "refs/heads/uncommitted".into(),
        old: None,
        new: Some(
            gix_hash::ObjectId::from_hex(b"1111111111111111111111111111111111111111").unwrap(),
        ),
    };
    crate::server::webhooks::reserve_refs(&h.server, repo, &"9".repeat(64), &[uncommitted])
        .await
        .unwrap();
    drain(&h).await;
    assert!(
        created.lock().await.is_empty(),
        "uncommitted refs must not escape"
    );

    stock_push(&h, &alice).await;
    let checkout = checkout_feature(&h, &alice).await;
    let remote = git_remote(&h, &alice, "team", "private").await;
    // Both refs share one publication: each must get its own stable delivery.
    git::success(
        checkout.path(),
        &[
            "push",
            remote.as_str(),
            "HEAD:refs/heads/topic/nested",
            "HEAD:refs/tags/v1",
        ],
    )
    .await;
    advance_feature(checkout.path(), remote.as_str()).await;
    git::success(
        checkout.path(),
        &[
            "push",
            remote.as_str(),
            ":refs/heads/topic/nested",
            ":refs/tags/v1",
        ],
    )
    .await;
    let head = git::success(checkout.path(), &["rev-parse", "HEAD"]).await;
    let branches = "/api/repos/team/private/branches";
    h.write(
        Method::POST,
        branches,
        &alice,
        json!({"name":"browser-ci", "source_oid":head}),
    )
    .await
    .error_for_status()
    .unwrap();
    h.write(
        Method::DELETE,
        branches,
        &alice,
        json!({"name":"browser-ci", "expected_oid":head}),
    )
    .await
    .error_for_status()
    .unwrap();
    h.write(
        Method::POST,
        "/api/repos/team/private/releases",
        &alice,
        json!({
            "request_id":Uuid::now_v7(), "tag_name":"v2", "target_oid":head,
            "title":"Ref webhook release", "body":"", "prerelease":false, "draft":false,
        }),
    )
    .await
    .error_for_status()
    .unwrap();
    git::success(checkout.path(), &["push", remote.as_str(), ":refs/tags/v2"]).await;
    drain(&h).await;
    for (index, rows) in [&created, &deleted].into_iter().enumerate() {
        let rows = rows.lock().await.clone();
        let expected = if index == 0 {
            vec![
                ("main", "branch"),
                ("feature", "branch"),
                ("topic/nested", "branch"),
                ("v1", "tag"),
                ("browser-ci", "branch"),
                ("v2", "tag"),
            ]
        } else {
            vec![
                ("topic/nested", "branch"),
                ("v1", "tag"),
                ("browser-ci", "branch"),
                ("v2", "tag"),
            ]
        };
        let mut actual = Vec::new();
        for row in &rows {
            assert_eq!(row.event, ["create", "delete"][index]);
            let mut mac = Hmac::<Sha256>::new_from_slice(secrets[index].as_bytes()).unwrap();
            mac.update(&row.body);
            let signature =
                blake3::Hash::from_hex(row.signature.strip_prefix("sha256=").unwrap()).unwrap();
            mac.verify_slice(signature.as_bytes()).unwrap();
            let payload: Value = serde_json::from_slice(&row.body).unwrap();
            actual.push((
                payload["data"]["ref"].as_str().unwrap().to_owned(),
                payload["data"]["ref_type"].as_str().unwrap().to_owned(),
            ));
            assert!(payload["data"].get("plan").is_none());
        }
        let mut expected: Vec<_> = expected
            .into_iter()
            .map(|(name, kind)| (name.to_owned(), kind.to_owned()))
            .collect();
        actual.sort();
        expected.sort();
        assert_eq!(
            actual, expected,
            "normal branch updates emit no create/delete event"
        );
        let view = h.json(&paths[index], &alice).await;
        let delivery = view["deliveries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["ref"] == "refs/tags/v1")
            .unwrap();
        assert_eq!(delivery["status"], "delivered");
        h.write(
            Method::POST,
            &paths[index],
            &alice,
            json!({"kind":"redeliver", "id":delivery["id"], "version":delivery["version"]}),
        )
        .await
        .error_for_status()
        .unwrap();
        drain(&h).await;
        let retried = if index == 0 {
            created.lock().await.clone()
        } else {
            deleted.lock().await.clone()
        };
        assert_eq!(
            retried.last().unwrap(),
            rows.iter()
                .find(|row| json!(row.id) == delivery["id"])
                .unwrap()
        );
    }
    h.close().await;
    for target in [created_target, deleted_target] {
        target.abort();
        let _ = target.await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires agent-browser and embedded UI with native Git and Cells"]
async fn native_browser_creates_managed_ref_webhook_and_sees_automatic_delivery() {
    let (endpoint, received, target) = receiver(false).await;
    let h = Harness::with_webhook_receivers([], None).await;
    let alice = h.login().await;
    stock_push(&h, &alice).await;
    let worker = tokio::spawn(crate::server::webhooks::run(h.server.clone()));
    let browser = Browser::new("ref-webhook");
    browser
        .run(&[
            "open",
            &format!("{}/team/private/settings/webhooks", h.origin),
        ])
        .await;
    browser.sign_in().await;
    browser.run(&["wait", "#webhook-new-url"]).await;
    browser
        .run(&["fill", "#webhook-new-url", endpoint.as_str()])
        .await;
    for name in [
        "Git pushes",
        "Pull requests",
        "Branch and tag creation",
        "Branch and tag deletion",
    ] {
        browser
            .run(&[
                "find", "role", "checkbox", "click", "--name", name, "--exact",
            ])
            .await;
    }
    browser
        .run(&[
            "find",
            "role",
            "button",
            "click",
            "--name",
            "Create webhook",
            "--exact",
        ])
        .await;
    browser.run(&["wait", "--text", "Hide secret"]).await;
    browser
        .run(&[
            "find",
            "role",
            "button",
            "click",
            "--name",
            "Hide secret",
            "--exact",
        ])
        .await;
    let checkout = checkout_feature(&h, &alice).await;
    let remote = git_remote(&h, &alice, "team", "private").await;
    git::success(
        checkout.path(),
        &["push", remote.as_str(), "HEAD:refs/heads/browser-ref"],
    )
    .await;
    git::success(
        checkout.path(),
        &["push", remote.as_str(), ":refs/heads/browser-ref"],
    )
    .await;
    tokio::time::timeout(std::time::Duration::from_secs(15), async {
        loop {
            let view = h.json(PATH, &alice).await;
            if view["deliveries"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|row| row["status"] == "delivered")
                .count()
                == 2
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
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
    browser
        .run(&["wait", "--text", "Branch or tag created"])
        .await;
    browser
        .run(&["wait", "--text", "Branch or tag deleted"])
        .await;
    let snapshot = browser.run(&["snapshot"]).await;
    assert!(snapshot.contains("refs/heads/browser-ref") && snapshot.contains("Delivered"));
    assert_eq!(received.lock().await.len(), 2);
    browser
        .run(&[
            "find",
            "role",
            "checkbox",
            "click",
            "--name",
            "Branch and tag creation",
            "--exact",
        ])
        .await;
    browser
        .run(&[
            "find",
            "role",
            "button",
            "click",
            "--name",
            "Save changes",
            "--exact",
        ])
        .await;
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let view = h.json(PATH, &alice).await;
            if view["subscription"]["create"] == false && view["subscription"]["delete"] == true {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    git::success(
        checkout.path(),
        &["push", remote.as_str(), "HEAD:refs/heads/delete-only"],
    )
    .await;
    git::success(
        checkout.path(),
        &["push", remote.as_str(), ":refs/heads/delete-only"],
    )
    .await;
    tokio::time::timeout(std::time::Duration::from_secs(15), async {
        loop {
            let view = h.json(PATH, &alice).await;
            if view["deliveries"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["ref"] == "refs/heads/delete-only" && row["status"] == "delivered")
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    let rows = received.lock().await.clone();
    assert_eq!(
        rows.len(),
        3,
        "editing the subscription must disable creation events"
    );
    assert_eq!(rows[2].event, "delete");
    drop(browser);
    h.server.cancellation.cancel();
    worker.await.unwrap().unwrap();
    h.close().await;
    target.abort();
    let _ = target.await;
}
