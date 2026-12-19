use super::*;

#[tokio::test]
async fn hosted_tree_uses_the_exact_authorized_repository() {
    let h = rooted().await;
    let (_, key) = alice(&h).await;
    rest(
        &h,
        &key,
        Method::POST,
        "/user/repos",
        Some(json!({"name":"starter","private":true,"auto_init":true})),
    )
    .await
    .error_for_status()
    .unwrap();
    for (name, expected) in [
        ("starter", StatusCode::OK),
        ("Starter", StatusCode::NOT_FOUND),
        ("missing", StatusCode::NOT_FOUND),
    ] {
        let path = format!("/crab/repos/alice/{name}/browse/tree?rev=main");
        assert_eq!(
            rest(&h, &key, Method::GET, &path, None).await.status(),
            expected,
            "{name}"
        );
    }
    h.close().await;
}

#[tokio::test]
async fn discovery_requires_repo_scope_and_keeps_work_cursors_bound_to_the_query() {
    let h = rooted().await;
    let (cookie, key) = alice(&h).await;
    let limited = token(&h, &cookie, &["read:org"]).await;
    for path in [
        "/crab/search/repos",
        "/crab/search/issues?q=report",
        "/crab/search/prs?q=report",
        "/crab/search/code?q=report",
        "/crab/status",
        "/crab/repos/alice/project/browse/tree",
        "/crab/repos/alice/project/browse/crab-content",
        "/crab/repos/alice/project/browse/lfs-content",
    ] {
        assert_eq!(
            rest(&h, &limited, Method::GET, path, None).await.status(),
            StatusCode::FORBIDDEN,
            "{path}"
        );
    }
    for (path, input) in [
        ("/user/repos", json!({"name":"project","private":true})),
        (
            "/repos/alice/project/issues",
            json!({"title":"First report"}),
        ),
        (
            "/repos/alice/project/issues",
            json!({"title":"Second report"}),
        ),
    ] {
        rest(&h, &key, Method::POST, path, Some(input))
            .await
            .error_for_status()
            .unwrap();
    }
    let first = rest(
        &h,
        &key,
        Method::GET,
        "/crab/status?kind=issue&limit=1",
        None,
    )
    .await
    .error_for_status()
    .unwrap()
    .json::<Value>()
    .await
    .unwrap();
    assert_eq!(first["items"][0]["repository"]["name"], "project");
    let cursor = first["next"].as_str().unwrap();
    let changed = format!("/crab/status?kind=issue&limit=1&relation=assigned&after={cursor}");
    assert!(
        rest(&h, &key, Method::GET, &changed, None)
            .await
            .status()
            .is_client_error()
    );
    for path in [
        "/crab/search/secrets",
        "/crab/repos/alice/project/browse/settings",
        "/crab/repos/alice/project/browse/crab-content?download=true",
        "/crab/repos/alice/project/browse/lfs-content?oid=abc",
    ] {
        assert_eq!(
            rest(&h, &key, Method::GET, path, None).await.status(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
    }
    h.close().await;
}

#[tokio::test]
async fn sparse_repository_pages_keep_the_scan_cursor_and_native_read_budget() {
    use crate::github::{Context, Dispatch, SCHEMA, graphql, objects};
    use axum::{Json, Router, extract::Query, routing::get};
    use std::{
        collections::HashMap,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
    };

    let h = rooted().await;
    let reads = Arc::new(AtomicUsize::new(0));
    let counter = reads.clone();
    let native=Router::new().route("/api/repos/personal",get(move |Query(params):Query<HashMap<String,String>>|{
        let index=counter.fetch_add(1,Ordering::Relaxed);
        async move {
            assert_eq!(params["q"],"is:private fork:false archived:true");
            assert_eq!(params["limit"],"1");
            if index==0 {
                assert!(!params.contains_key("after"));
                Json(json!({"repositories":[],"next":"sparse+/="}))
            } else {
                assert_eq!(params["after"],"sparse+/=");
                Json(json!({"repositories":[{"id":uuid::Uuid::now_v7(),"owner":"me","name":"target","archived":true,"visibility":"private","fork":false}],"next":null}))
            }
        }
    }));
    let context = Context::new(
        h.server.clone(),
        crate::auth::Principal::local(),
        &Dispatch(native),
        &Default::default(),
    );
    let mut request=graphql::Request{
        query:"query($after:String){viewer{repositories(first:1,after:$after,visibility:PRIVATE,isFork:false,isArchived:true){nodes{nameWithOwner} pageInfo{hasNextPage endCursor}}}}".into(),
        operation_name:None,
        variables:Default::default(),
    };
    for page in 1..=2 {
        let reply = graphql::execute(
            SCHEMA.as_ref().unwrap(),
            &context,
            &objects::Query,
            &objects::Mutation,
            &request,
        )
        .await;
        assert!(reply.get("errors").is_none(), "{reply}");
        let result = &reply["data"]["viewer"]["repositories"];
        assert_eq!(reads.load(Ordering::Relaxed), page);
        assert_eq!(result["pageInfo"]["hasNextPage"], page == 1);
        if page == 1 {
            assert_eq!(result["nodes"], json!([]));
            assert_eq!(result["pageInfo"]["endCursor"], "sparse+/=");
            request
                .variables
                .insert("after".into(), result["pageInfo"]["endCursor"].clone());
        } else {
            assert_eq!(result["nodes"][0]["nameWithOwner"], "me/target");
        }
    }
    drop(context);
    h.close().await;
}
