use super::*;
use uuid::Uuid;

#[tokio::test]
async fn project_writes_bind_repository_scope_command_and_item_revision() {
    let h = rooted().await;
    let (cookie, writer) = alice(&h).await;
    let reader = token(&h, &cookie, &["read:org"]).await;
    rest(
        &h,
        &writer,
        Method::POST,
        "/user/repos",
        Some(json!({"name":"plan","private":true})),
    )
    .await
    .error_for_status()
    .unwrap();
    let root = "/crab/repos/alice/plan/projects";
    let preview = rest(&h, &writer, Method::GET, root, None)
        .await
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let repository = &preview["repository_id"];
    let project = Uuid::now_v7();
    let commands = format!("{root}/commands");
    let request = |command: Value| json!({"repository_id":repository,"request_id":Uuid::now_v7(),"command":command});
    let create =
        request(json!({"kind":"create","id":project,"name":"Delivery","template":"board"}));
    let mut wrong = create.clone();
    wrong["repository_id"] = json!(Uuid::now_v7());
    for (key, body) in [
        (&reader, create.clone()),
        (&writer, wrong),
        (
            &writer,
            request(json!({"kind":"sub_issue","parent":1,"title":"unexpected","body":""})),
        ),
    ] {
        assert!(
            rest(&h, key, Method::POST, &commands, Some(body))
                .await
                .status()
                .is_client_error()
        );
    }
    assert_eq!(
        h.json("/api/repos/alice/plan/projects", &cookie).await["items"],
        json!([])
    );
    for _ in 0..2 {
        let receipt = rest(&h, &writer, Method::POST, &commands, Some(create.clone()))
            .await
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(receipt["project"], json!(project));
        assert_eq!(receipt["version"], 1);
    }
    let id = Uuid::now_v7();
    let draft = |title: &str| {
        request(json!({"kind":"item","project":project,"version":0,
        "item":{"id":id,"subject":null,"title":title,"body":"","status":"Todo","priority":0,"start":null,"end":null,"values":{}}}))
    };
    rest(&h, &writer, Method::POST, &commands, Some(draft("First")))
        .await
        .error_for_status()
        .unwrap();
    let stale = rest(&h, &writer, Method::POST, &commands, Some(draft("Second"))).await;
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    let page = h
        .json(
            &format!("/api/repos/alice/plan/projects/{project}/items"),
            &cookie,
        )
        .await;
    assert_eq!(page["page"]["items"][0]["item"]["title"], "First");
    h.close().await;
}

#[tokio::test]
async fn ruleset_check_requires_a_scoped_token_and_a_branch_or_tag() {
    let h = rooted().await;
    let (cookie, writer) = alice(&h).await;
    let reader = token(&h, &cookie, &["read:org"]).await;
    rest(
        &h,
        &writer,
        Method::POST,
        "/user/repos",
        Some(json!({"name":"policy","private":true})),
    )
    .await
    .error_for_status()
    .unwrap();
    let path = "/crab/repos/alice/policy/rulesets/check?reference=";
    let main = format!("{path}refs/heads/main");
    let data = rest(&h, &writer, Method::GET, &main, None)
        .await
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(data["matches"], json!([]));
    assert!(
        rest(&h, &reader, Method::GET, &main, None)
            .await
            .status()
            .is_client_error()
    );
    for reference in ["refs/notes/foo", "refs/heads/../main", "refs/tags/"] {
        assert!(
            rest(
                &h,
                &writer,
                Method::GET,
                &format!("{path}{reference}"),
                None
            )
            .await
            .status()
            .is_client_error()
        );
    }
    h.close().await;
}
