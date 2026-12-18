use super::*;

#[tokio::test]
async fn discussion_writes_require_repo_scope_identity_and_current_version() {
    let h = rooted().await;
    let (cookie, writer) = alice(&h).await;
    let reader = token(&h, &cookie, &["read:org"]).await;
    for (path, input) in [
        ("/user/repos", json!({"name":"project","private":true})),
        ("/repos/alice/project/issues", json!({"title":"Report"})),
    ] {
        rest(&h, &writer, Method::POST, path, Some(input))
            .await
            .error_for_status()
            .unwrap();
    }
    let path = "/crab/repos/alice/project/issues/1/lock";
    let preview = rest(&h, &writer, Method::GET, path, None)
        .await
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(preview["data"]["locked"], false);
    let input = json!({"repository_id":preview["repository_id"],
        "input":{"version":preview["data"]["version"], "change":{"kind":"lock","reason":"resolved"}}});
    let mut wrong = input.clone();
    wrong["repository_id"] = json!(uuid::Uuid::now_v7());
    let mut stale = input.clone();
    stale["input"]["change"] = json!({"kind":"unlock"});
    for (key, change, expected) in [
        (&reader, input.clone(), StatusCode::FORBIDDEN),
        (&writer, wrong, StatusCode::CONFLICT),
        (&writer, input.clone(), StatusCode::OK),
        // A replay of the same lock recovers the response. A competing
        // unlock with that original version must not undo the lock.
        (&writer, input, StatusCode::OK),
        (&writer, stale, StatusCode::CONFLICT),
    ] {
        assert_eq!(
            rest(&h, key, Method::POST, path, Some(change.clone()))
                .await
                .status(),
            expected,
            "Unexpected response for {change}"
        );
    }
    let saved = h
        .json("/api/repos/alice/project/issues/1/lock", &cookie)
        .await;
    assert_eq!(saved["reason"], "resolved");
    assert_eq!(saved["version"], 1);
    let invalid = "/crab/repos/alice/project/issues/1/auto-merge";
    assert_eq!(
        rest(&h, &writer, Method::GET, invalid, None).await.status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    h.close().await;
}
