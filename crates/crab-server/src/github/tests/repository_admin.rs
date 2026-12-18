use super::*;
use uuid::Uuid;

#[tokio::test]
async fn versioned_edits_reject_wrong_id_stale_version_and_insufficient_scope() {
    let h = rooted().await;
    let (cookie, writer) = alice(&h).await;
    let reader = token(&h, &cookie, &["read:org"]).await;
    let request = Uuid::now_v7();
    let created = rest(&h,&writer,Method::POST,"/user/repos",Some(json!({
        "crab_request_id":request,"name":"starter","private":true,"auto_init":true,"gitignore_template":"Rust","license_template":"MIT"
    }))).await.error_for_status().unwrap().json::<Value>().await.unwrap();
    assert_eq!(created["default_branch"], "main");
    for (candidate, matches) in [(request, true), (Uuid::now_v7(), false)] {
        let lookup = format!("/repos/alice/starter?crab_request_id={candidate}");
        let read = rest(&h, &writer, Method::GET, &lookup, None)
            .await
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(read["crab_creation_verified"], matches);
    }
    for (template, matches) in [("Rust", true), ("C%2B%2B", false)] {
        let lookup = format!(
            "/repos/alice/starter?crab_request_id={request}&crab_readme=true&crab_license=MIT&crab_gitignore={template}"
        );
        let read = rest(&h, &writer, Method::GET, &lookup, None)
            .await
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(read["crab_initial_commit_verified"], matches);
    }
    let path = "/crab/repos/alice/starter/description";
    let preview = rest(&h, &writer, Method::GET, path, None)
        .await
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let id = &preview["repository_id"];
    assert_eq!(preview["data"]["version"], 0);
    let edit = |id: &Value, text: &str| {
        Some(json!({"repository_id":id,"input":{"description":text,"version":0}}))
    };
    for (key, body, expected) in [
        (&reader, edit(id, "denied"), StatusCode::FORBIDDEN),
        (
            &writer,
            edit(&json!(Uuid::now_v7()), "wrong"),
            StatusCode::CONFLICT,
        ),
        (&writer, edit(id, "accepted"), StatusCode::OK),
        (&writer, edit(id, "stale"), StatusCode::CONFLICT),
    ] {
        assert_eq!(
            rest(&h, key, Method::POST, path, body).await.status(),
            expected
        );
    }
    let saved = h
        .json(
            &format!("/api/repositories/{}/description", id.as_str().unwrap()),
            &cookie,
        )
        .await;
    assert_eq!(saved, json!({"description":"accepted","version":1}));
    h.close().await;
}

#[tokio::test]
async fn template_catalog_round_trips_native_keys_and_rejects_unknown_names() {
    let h = rooted().await;
    let (_, writer) = alice(&h).await;
    for (kind, key) in [("gitignore", "C++"), ("license", "MIT")] {
        let path = format!("/crab/templates/{kind}");
        let items = rest(&h, &writer, Method::GET, &path, None)
            .await
            .error_for_status()
            .unwrap()
            .json::<Vec<String>>()
            .await
            .unwrap();
        assert!(items.iter().any(|name| name == key));
        let result = rest(&h, &writer, Method::GET, &format!("{path}/{key}"), None)
            .await
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(result["name"], key);
        assert_eq!(
            rest(&h, &writer, Method::GET, &format!("{path}/unknown"), None)
                .await
                .status(),
            StatusCode::NOT_FOUND
        );
    }
    h.close().await;
}
