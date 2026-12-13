use super::super::tests::{SETTINGS, open_pull, require, required_check};
use super::*;
use crate::tests::http::Harness;
use reqwest::Method;

#[tokio::test(flavor = "multi_thread")]
async fn required_workflow_uses_the_pull_revision_and_aborted_builds_never_pass() {
    let h = Harness::with_pipelines(|_| async { Pipelines::default() }).await;
    let alice = h.login().await;
    let (_source, _write, head, base) = open_pull(&h, &alice).await;
    let pipeline = Uuid::now_v7();
    let workflow = Uuid::now_v7();
    let sha = head.clone();
    let handler = move |headers: HeaderMap, uri: axum::http::Uri| async move {
        Json(match uri.path() {
            "/circleci.com/api/v2/project/gh/team/source/pipeline" => {
                assert_eq!(headers["circle-token"], "fixture-token");
                json!({"items":[
                    {"project_slug":"gh/team/source","id":Uuid::now_v7(),"number":1,"vcs":{"revision":base}},
                    {"project_slug":"gh/team/source","id":pipeline,"number":2,"vcs":{"revision":sha}}
                ]})
            }
            path if path == format!("/circleci.com/api/v2/pipeline/{pipeline}/workflow") => {
                assert_eq!(headers["circle-token"], "fixture-token");
                json!({"items":[{"project_slug":"gh/team/source","pipeline_id":pipeline,"id":workflow,"name":"tests","status":"success"}]})
            }
            "/api.bitrise.io/v0.1/apps/mobile/builds" => {
                assert_eq!(headers["authorization"], "fixture-token");
                assert_eq!(uri.query(), Some("workflow=ios&limit=50"));
                json!({"data":[
                    {"slug":"old","commit_hash":base,"triggered_workflow":"ios","status":1},
                    {"slug":"other","commit_hash":sha,"triggered_workflow":"android","status":1},
                    {"slug":"current","commit_hash":sha,"triggered_workflow":"ios","status":4}
                ]})
            }
            _ => panic!("unexpected request {uri}"),
        })
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        axum::serve(listener, Router::new().fallback(get(handler)))
            .await
            .unwrap()
    });
    let circle = Uuid::now_v7();
    let bitrise = Uuid::now_v7();
    for (id, job) in [
        (
            circle,
            json!({"provider":"circleci","project_slug":"gh/team/source","workflow":"tests"}),
        ),
        (
            bitrise,
            json!({"provider":"bitrise","app_slug":"mobile","workflow":"ios"}),
        ),
    ] {
        let setup = json!({"id":id,"name":job["provider"],"configuration":{"job":job,"secret":"fixture-token"}});
        let saved = h
            .write(
                Method::POST,
                &format!("{SETTINGS}/configure"),
                &alice,
                setup,
            )
            .await
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(saved, json!({"attached":true}));
    }
    require(&h, &alice, circle, false).await;
    let repo = &h.server.repositories.values()[0];
    deployments::FIXTURE
        .scope(origin, sweep(&h.server, repo, None))
        .await
        .unwrap();
    assert_eq!(required_check(&h, &alice).await["state"], "success");
    for (id, build, conclusion) in [
        (circle, workflow.to_string(), "success"),
        (bitrise, "current".to_owned(), "cancelled"),
    ] {
        let runs = h.json(&format!("{SETTINGS}/{id}/runs"), &alice).await;
        assert_eq!(runs[0]["oid"], head);
        assert_eq!(runs[0]["build"], build);
        assert_eq!(runs[0]["conclusion"], conclusion);
    }
    task.abort();
    h.close().await;
}
