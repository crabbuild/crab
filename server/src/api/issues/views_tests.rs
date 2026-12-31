use crate::tests::http::{Harness, browser::Browser};
use axum::http::{StatusCode, header};
use reqwest::Method;
use serde_json::{Value, json};
use uuid::Uuid;

const ROUTE: &str = "/api/repos/team/private/issue-views";

fn view(id: Uuid) -> Value {
    json!({"id":id,"name":"Triage","icon":"bug","query":"is:issue is:open label:bug","sort":"updated","direction":"desc"})
}

#[test]
fn existing_account_views_default_to_the_bookmark_icon() {
    use crate::cells::directory::issue_views::{Collection, Icon};
    let mut item = view(Uuid::now_v7());
    item.as_object_mut().unwrap().remove("icon");
    let stored: Collection = serde_json::from_value(json!({"version":4,"items":[item]})).unwrap();
    assert_eq!(stored.items[0].icon, Icon::Bookmark);
}

#[test]
fn view_layouts_reject_unknown_modes_and_duplicate_columns() {
    use crate::cells::directory::issue_views::Update;
    let mut item = view(Uuid::now_v7());
    item["layout"] = json!({"mode":"table","group":"Parent","hidden":["State","State"]});
    let update: Update = serde_json::from_value(json!({"version":0,"items":[item]})).unwrap();
    assert!(update.validate().is_err());
    item["layout"] = json!({"mode":"invalid","group":"None","hidden":[]});
    assert!(serde_json::from_value::<Update>(json!({"version":0,"items":[item]})).is_err());
}

#[tokio::test]
async fn personal_issue_views_preserve_privacy_versions_and_deletion() {
    let h = Harness::new(false).await;
    let alice = h.login().await;
    let mut item = view(Uuid::now_v7());
    item["layout"] = json!({"mode":"board","group":"Parent","hidden":["Author","Opened"]});
    let create = json!({"version":0,"items":[item]});
    assert_eq!(
        h.http
            .put(format!("{}{ROUTE}", h.origin))
            .header(header::COOKIE, &alice)
            .json(&create)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    let saved: Value = h
        .write(Method::PUT, ROUTE, &alice, create.clone())
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(saved, json!({"version":1,"items":[item]}));
    assert_eq!(
        h.write(Method::PUT, ROUTE, &alice, create.clone())
            .await
            .json::<Value>()
            .await
            .unwrap(),
        saved
    );
    h.add_repository("other").await;
    assert_eq!(
        h.json("/api/repos/team/other/issue-views", &alice).await,
        json!({"version":0,"items":[]})
    );
    let second_session = h.login().await;
    assert_eq!(h.json(ROUTE, &second_session).await, saved);
    *h.provider.mode.lock().await = "member".into();
    let bob = h.login().await;
    assert_eq!(h.json(ROUTE, &bob).await, json!({"version":0,"items":[]}));
    let mut bobs = item.clone();
    bobs["name"] = json!("Bob's triage");
    assert!(
        h.write(
            Method::PUT,
            ROUTE,
            &bob,
            json!({"version":0,"items":[bobs]})
        )
        .await
        .status()
        .is_success()
    );
    assert_eq!(h.json(ROUTE, &alice).await, saved);
    let deleted = json!({"version":1,"items":[]});
    for _ in 0..2 {
        assert_eq!(
            h.write(Method::PUT, ROUTE, &alice, deleted.clone())
                .await
                .json::<Value>()
                .await
                .unwrap(),
            json!({"version":2,"items":[]})
        );
    }
    assert_eq!(
        h.write(Method::PUT, ROUTE, &alice, create).await.status(),
        StatusCode::CONFLICT
    );
    assert_eq!(h.json(ROUTE, &alice).await, json!({"version":2,"items":[]}));
    h.close().await;
}

#[tokio::test]
async fn invalid_or_foreign_scoped_views_do_not_change_saved_state() {
    let h = Harness::new(false).await;
    let alice = h.login().await;
    let item = view(Uuid::now_v7());
    let mut invalid_query = item.clone();
    invalid_query["query"] = json!("unknown:filter");
    let mut invalid_name = item.clone();
    invalid_name["name"] = json!(" ");
    let mut nil_id = item.clone();
    nil_id["id"] = json!(Uuid::nil());
    let mut long_name = item.clone();
    long_name["name"] = json!("x".repeat(81));
    let mut long_query = item.clone();
    long_query["query"] = json!("x".repeat(257));
    let too_many: Vec<_> = (0..25).map(|_| view(Uuid::now_v7())).collect();
    let mut invalid_sort = item.clone();
    invalid_sort["sort"] = json!("unsupported");
    let mut invalid_icon = item.clone();
    invalid_icon["icon"] = json!("unknown-icon");
    // Axum rejects JSON schema errors before native domain validation.
    for (body, status) in [
        (
            json!({"version":0,"items":[invalid_icon]}),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            json!({"version":0,"items":[invalid_query]}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"version":0,"items":[invalid_name]}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"version":0,"items":[invalid_sort]}),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            json!({"version":0,"items":[nil_id]}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"version":0,"items":[long_name]}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"version":0,"items":[long_query]}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"version":0,"items":too_many}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"version":0,"items":[item,item]}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"version":0,"items":[],"repository":Uuid::now_v7()}),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
    ] {
        assert_eq!(
            h.write(Method::PUT, ROUTE, &alice, body).await.status(),
            status
        );
    }
    assert_eq!(
        h.http
            .get(format!("{}/api/repos/team/missing/issue-views", h.origin))
            .header(header::COOKIE, &alice)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(h.json(ROUTE, &alice).await, json!({"version":0,"items":[]}));
    h.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires agent-browser and embedded UI; real OIDC sessions and native Cells"]
async fn native_browser_issue_views_sync_privately_and_reject_concurrent_edits() {
    let h = Harness::new(false).await;
    let catalog = h.server.catalog().unwrap();
    catalog
        .mark_cell_ready(h.server.repositories.values()[0].id)
        .await
        .unwrap();
    h.server
        .install_catalog(catalog.load().await.unwrap().0)
        .await
        .unwrap();
    let alice = h.login().await;
    let first = Browser::new("issue-views-first");
    let second = Browser::new("issue-views-second");
    let other = Browser::new("issue-views-other");
    let page = format!("{}/team/private/issues/views", h.origin);
    first.run(&["open", &page]).await;
    first.sign_in().await;
    first.run(&["wait", "--text", "No saved views yet"]).await;
    first
        .run(&[
            "find",
            "role",
            "combobox",
            "fill",
            "--name",
            "Search issues",
            "--exact",
            "is:issue is:open label:bug",
        ])
        .await;
    first
        .run(&[
            "find", "role", "button", "click", "--name", "Search", "--exact",
        ])
        .await;
    assert_eq!(h.json(ROUTE, &alice).await["items"], json!([]));
    first
        .run(&[
            "find",
            "role",
            "button",
            "click",
            "--name",
            "Save view",
            "--exact",
        ])
        .await;
    first
        .run(&["find", "label", "View name", "fill", "Triage"])
        .await;
    first
        .run(&[
            "find",
            "role",
            "button",
            "click",
            "--name",
            "Save view",
            "--exact",
        ])
        .await;
    first.run(&["wait", "--text", "Triage"]).await;
    assert_eq!(h.json(ROUTE, &alice).await["items"][0]["icon"], "bookmark");
    first.run(&["reload"]).await;
    first.run(&["wait", "--text", "Triage"]).await;
    second.run(&["open", &page]).await;
    second.sign_in().await;
    second.run(&["wait", "[aria-label='Saved view']"]).await;
    let id = h.json(ROUTE, &alice).await["items"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    second.choose_select("[aria-label='Saved view']", &id).await;
    second
        .run(&[
            "find",
            "role",
            "button",
            "click",
            "--name",
            "Save view",
            "--exact",
        ])
        .await;
    second
        .run(&["find", "label", "View name", "fill", "Stale draft"])
        .await;
    first
        .run(&[
            "find",
            "role",
            "button",
            "click",
            "--name",
            "Save view",
            "--exact",
        ])
        .await;
    first
        .run(&["find", "label", "View name", "fill", "Bugs"])
        .await;
    first
        .run(&[
            "find",
            "role",
            "button",
            "click",
            "--name",
            "Save view",
            "--exact",
        ])
        .await;
    first.run(&["wait", "--text", "Bugs"]).await;
    second
        .run(&[
            "find",
            "role",
            "button",
            "click",
            "--name",
            "Save view",
            "--exact",
        ])
        .await;
    second.run(&["wait", "[role=alert]"]).await;
    assert_eq!(h.json(ROUTE, &alice).await["items"][0]["name"], "Bugs");
    second
        .run(&[
            "find",
            "role",
            "button",
            "click",
            "--name",
            "Discard draft and reload views",
            "--exact",
        ])
        .await;
    second.run(&["wait", "--text", "Bugs"]).await;
    *h.provider.mode.lock().await = "member".into();
    other.run(&["open", &page]).await;
    other.sign_in().await;
    other.run(&["wait", "--text", "No saved views yet"]).await;
    second.choose_select("[aria-label='Saved view']", &id).await;
    let url = url::Url::parse(second.run(&["get", "url"]).await.trim()).unwrap();
    assert!(
        url.query_pairs()
            .any(|(key, value)| key == "q" && value == "is:issue is:open label:bug")
    );
    first
        .run(&[
            "find",
            "role",
            "button",
            "click",
            "--name",
            "Delete view Bugs",
            "--exact",
        ])
        .await;
    first.run(&["wait", "--text", "No saved views yet"]).await;
    assert_eq!(h.json(ROUTE, &alice).await["items"], json!([]));
    drop((first, second, other));
    h.close().await;
}

#[tokio::test]
async fn shared_views_are_member_readable_maintainer_managed_and_separate_from_private_views() {
    let h = Harness::new(false).await;
    let alice = h.login().await;
    let shared = format!("{ROUTE}/shared");
    let mut item = view(Uuid::now_v7());
    item["query"] = json!("is:blocked OR has:sub-issue");
    let create = json!({"version":0,"items":[item]});
    let saved = json!({"version":1,"items":[item]});
    for _ in 0..2 {
        assert_eq!(
            h.write(Method::PUT, &shared, &alice, create.clone())
                .await
                .json::<Value>()
                .await
                .unwrap(),
            saved
        );
    }
    assert_eq!(
        h.write(
            Method::PUT,
            &shared,
            &alice,
            json!({"version":0,"items":[]})
        )
        .await
        .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(h.json(ROUTE, &alice).await, json!({"version":0,"items":[]}));
    *h.provider.mode.lock().await = "member".into();
    let bob = h.login().await;
    assert_eq!(h.json(&shared, &bob).await, saved);
    assert_eq!(
        h.write(Method::PUT, &shared, &bob, json!({"version":1,"items":[]}))
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(h.json(&shared, &alice).await, saved);
    h.close().await;
}
