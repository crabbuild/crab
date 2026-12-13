use super::super::tests::{SETTINGS, open_pull, require, required_check};
use super::*;
use crate::tests::http::Harness;
use reqwest::Method;

tokio::task_local! {
    pub(in crate::api::integrations::pipelines) static FIXTURE: String;
}

// Only the task running this test can direct requests to the local fixture.
pub(in crate::api::integrations::pipelines) fn route(
    request: reqwest::RequestBuilder,
) -> reqwest::RequestBuilder {
    let Ok(origin) = FIXTURE.try_with(Clone::clone) else {
        return request;
    };
    let (client, request) = request.build_split();
    let mut request = request.unwrap();
    let url = request.url();
    assert_eq!(url.scheme(), "https");
    let mut local = url::Url::parse(&format!(
        "{origin}/{}{}",
        url.host_str().unwrap(),
        url.path()
    ))
    .unwrap();
    local.set_query(url.query());
    *request.url_mut() = local;
    reqwest::RequestBuilder::from_parts(client, request)
}

const ACCOUNT: &str = "0123456789abcdef0123456789abcdef";

#[tokio::test(flavor = "multi_thread")]
async fn discover_and_import_deployments_for_a_real_pull_without_issuing_runner_credentials() {
    let h = Harness::with_pipelines(|_| async { Pipelines::default() }).await;
    let alice = h.login().await;
    let (_source, _write, head, base) = open_pull(&h, &alice).await;
    let sha = head.clone();
    let reply = move |headers: HeaderMap, uri: axum::http::Uri| async move {
        assert!(headers["authorization"] == "Bearer fixture-token");
        let value = match uri.path() {
            "/api.vercel.com/v10/projects" => {
                json!({"projects":[{"accountId":"team_ci","id":"prj_web","name":"web","env":["private"]},{"accountId":"other","id":"prj_other","name":"other"}]})
            }
            "/api.netlify.com/api/v1/sites" => {
                json!([{"id":"site-1","name":"docs","build_settings":{"env":"private"}}])
            }
            "/api.cloudflare.com/client/v4/accounts/0123456789abcdef0123456789abcdef/pages/projects" =>
            {
                assert_eq!(uri.query(), Some("per_page=10"));
                json!({"success":true,"result":[{"name":"pages","env_vars":{"private":true}}]})
            }
            "/api.render.com/v1/services" => {
                json!([{"service":{"id":"srv-app","name":"app","serviceDetails":"private"}}])
            }
            "/api.vercel.com/v7/deployments" => {
                let query = uri.query().unwrap();
                assert!(
                    query.contains(&format!("sha={sha}"))
                        && query.contains("teamId=team_ci")
                        && query.contains("projectId=prj_web")
                );
                json!({"deployments":[{"uid":"web-1","ownerId":"team_ci","projectId":"prj_web","target":null,"gitSource":{"sha":sha},"readyState":"READY"}]})
            }
            "/api.netlify.com/api/v1/sites/site-1/deploys" => json!([
                {"site_id":"site-1","id":"old","state":"ready","commit_ref":base,"context":"deploy-preview"},
                {"site_id":"site-1","id":"docs-1","state":"error","commit_ref":sha,"context":"deploy-preview"}]),
            "/api.cloudflare.com/client/v4/accounts/0123456789abcdef0123456789abcdef/pages/projects/pages/deployments" =>
            {
                assert_eq!(uri.query(), Some("env=preview&per_page=10"));
                json!({"success":true,"result":[
                {"project_name":"pages","id":"pages-1","environment":"preview","deployment_trigger":{"metadata":{"commit_hash":sha,"commit_dirty":false}},"latest_stage":{"name":"build","status":"success"}}]})
            }
            "/api.render.com/v1/services/srv-app/deploys" => {
                json!([{"deploy":{"id":"app-1","status":"live","commit":{"id":sha}}}])
            }
            _ => panic!("Unexpected provider route {uri}"),
        };
        Json(value)
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        axum::serve(listener, Router::new().fallback(get(reply)))
            .await
            .unwrap()
    });
    let jobs = [
        (
            Account::Vercel("team_ci".into()),
            "prj_web",
            "web",
            json!({"provider":"vercel","team_id":"team_ci","project_id":"prj_web","environment":"preview"}),
            "web-1",
            json!("success"),
        ),
        (
            Account::Netlify,
            "site-1",
            "docs",
            json!({"provider":"netlify","site_id":"site-1","context":"deploy-preview"}),
            "docs-1",
            json!("failure"),
        ),
        (
            Account::CloudflarePages(ACCOUNT.into()),
            "pages",
            "pages",
            json!({"provider":"cloudflare_pages","account_id":ACCOUNT,"project":"pages","environment":"preview"}),
            "pages-1",
            Value::Null,
        ),
        (
            Account::Render,
            "srv-app",
            "app",
            json!({"provider":"render","service_id":"srv-app"}),
            "app-1",
            json!("success"),
        ),
    ];
    let mut expected = vec![];
    for (account, id, name, job, build, conclusion) in jobs {
        let options = FIXTURE
            .scope(origin.clone(), account.resources("fixture-token"))
            .await
            .unwrap();
        assert_eq!(options, json!([{"id":id,"name":name}]));
        let connection = Uuid::now_v7();
        let setup = json!({"id":connection,"name":name,"configuration":{"job":job,"secret":"fixture-token"}});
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
        if matches!(account, Account::Netlify) {
            require(&h, &alice, connection, false).await;
        }
        expected.push((connection, build, conclusion));
    }
    let repo = &h.server.repositories.values()[0];
    FIXTURE
        .scope(origin, sweep(&h.server, repo, None))
        .await
        .unwrap();
    for (connection, build, conclusion) in expected {
        let runs = h
            .json(&format!("{SETTINGS}/{connection}/runs"), &alice)
            .await;
        assert_eq!(runs[0]["oid"], head);
        assert_eq!(runs[0]["build"], build);
        assert_eq!(runs[0]["conclusion"], conclusion);
    }
    assert_eq!(required_check(&h, &alice).await["state"], "failure");
    assert!(
        !h.json(SETTINGS, &alice)
            .await
            .to_string()
            .contains("fixture-token")
    );
    task.abort();
    h.close().await;
}

#[test]
fn production_requires_promoted_git_source_and_unambiguous_result() {
    let target = Target::Vercel(Vercel {
        team_id: "team_ci".into(),
        project_id: "prj_web".into(),
        environment: "production".into(),
    });
    let row = json!({"uid":"dpl_1","ownerId":"team_ci","projectId":"prj_web","target":"production","gitSource":{"sha":"head"},"readyState":"READY","readySubstate":"PROMOTED"});
    let read = |rows: Value| target.verify(&json!({"deployments":rows}), "head");
    assert!(matches!(
        read(json!([row])),
        Ok(Some(Outcome {
            conclusion: Some(CheckConclusion::Success),
            ..
        }))
    ));
    assert!(read(json!([row, row])).is_err());
    for (field, other) in [
        ("ownerId", json!("other")),
        ("projectId", json!("other")),
        ("gitSource", json!({"sha":"base"})),
        ("target", Value::Null),
        ("customEnvironment", json!({"id":"custom"})),
    ] {
        let mut changed = row.clone();
        changed[field] = other;
        assert!(matches!(read(json!([changed])), Ok(None)), "{field}");
    }
    let mut staged = row;
    staged["readySubstate"] = json!("STAGED");
    assert!(matches!(
        read(json!([staged])),
        Ok(Some(Outcome {
            conclusion: None,
            ..
        }))
    ));
}

#[test]
fn incomplete_or_skipped_deployments_do_not_pass() {
    assert_eq!(
        pages(&json!({"latest_stage":{"name":"deploy","status":"success"}})),
        Some(CheckConclusion::Success)
    );
    assert_eq!(
        pages(
            &json!({"deployment_trigger":{"metadata":{"commit_dirty":true}},"latest_stage":{"name":"deploy","status":"success"}})
        ),
        Some(CheckConclusion::ActionRequired)
    );
    assert_eq!(
        netlify(&json!({"state":"ready","skipped":true})),
        Some(CheckConclusion::Skipped)
    );
    assert_eq!(
        render(&json!({"status":"deactivated"})),
        Some(CheckConclusion::ActionRequired)
    );
}
