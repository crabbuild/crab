use super::*;

pub(super) async fn current(server: &Server, org: Uuid, id: Uuid, version: u64) -> Result<Entry> {
    entries(server, org)
        .await?
        .into_iter()
        .find(|entry| entry.id == id && entry.version == version)
        .ok_or(Error::Conflict)
}

async fn configuration(server: &Server, org: Uuid, entry: &Entry) -> Result<Configuration> {
    vault::configuration(server, org, entry.id, &entry.revision, entry.authorization).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Update {
    expected: u64,
    name: String,
}

pub(super) async fn update(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((org, id)): Path<(Uuid, Uuid)>,
    Json(input): Json<Update>,
) -> Result<Json<Value>> {
    let actor = owner(&server, &principal, org).await?;
    let expected = input.expected;
    write(
        server,
        principal,
        org,
        Change {
            actor,
            action: Action::Update {
                id,
                expected,
                name: input.name,
            },
        },
    )
    .await?;
    Ok(Json(json!({"updated":true})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Test {
    expected: u64,
    sha: Option<String>,
}

pub(super) async fn test_connection(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((org, id)): Path<(Uuid, Uuid)>,
    Json(input): Json<Test>,
) -> Result<Json<Value>> {
    owner(&server, &principal, org).await?;
    let entry = current(&server, org, id, input.expected).await?;
    let config = configuration(&server, org, &entry).await?;
    let result = inspect(&server, config, input.sha.as_deref()).await?;
    // Discard results if the connection was revoked or rotated during the request.
    current(&server, org, id, input.expected).await?;
    owner(&server, &principal, org).await?;
    Ok(Json(result))
}

async fn inspect(server: &Server, config: Configuration, sha: Option<&str>) -> Result<Value> {
    let token = &config.secret;
    match &config.job {
        Job::GithubActions(job) => {
            let client = github::GitHubActions::from_pem(job, token.as_bytes())
                .map_err(|_| Error::Invalid("Check the GitHub App key"))?;
            let items = client.workflows().await?;
            Ok(json!({"items":items,"selected":job.workflow}))
        }
        Job::Gitlab(job) => {
            let items = gitlab::resources(token).await?;
            Ok(json!({"items":items,"selected":job.project_id}))
        }
        Job::AzurePipelines(job) => {
            let items = azure::resources(&job.organization, &job.project, token).await?;
            Ok(json!({"items":items,"selected":job.pipeline_id}))
        }
        Job::Buildkite(job) => {
            let items: Vec<_> = buildkite::pipelines(&job.organization, token)
                .await?
                .into_iter()
                .map(|p| json!({"id":p.id, "name":p.name}))
                .collect();
            Ok(json!({"items":items,"selected":job.pipeline_id}))
        }
        Job::External(_) => Err(Error::Invalid(
            "Check the external runner through a repository run",
        )),
        _ => {
            let Source::Results(reader) = config.adapter(server)? else {
                return Err(Error::Invalid("This connector has no read-only test"));
            };
            reader.inspect(sha).await
        }
    }
}

#[cfg(test)]
#[tokio::test]
async fn only_the_owner_can_rotate_a_pinned_target_and_test_the_saved_credential() {
    use crate::tests::http::Harness;
    use reqwest::Method;
    let h = Harness::with_pipelines(|_| async { Pipelines::default() }).await;
    let (org, _, _) = crate::tests::http::organizations::bootstrap(&h).await;
    let alice = h.login().await;
    let path = format!("/api/organizations/{org}/integrations");
    let id = Uuid::now_v7();
    let setup = json!({"id":id,"name":"Site","configuration":{"job":{"provider":"netlify","site_id":"site","context":"production"},"secret":"fixture-original"}});
    h.write(Method::POST, &path, &alice, setup.clone())
        .await
        .error_for_status()
        .unwrap();
    let before = current(&h.server, org, id, 0).await.unwrap();
    let url = format!("{path}/{id}");
    let account = before.authorization.unwrap();
    let accounts = format!("{path}/connections");
    let update = json!({"action":"rotate","id":account,"expected":0,"secret":"fixture-rotated"});
    let reference = json!({"id":account,"version":0});
    let second = Uuid::now_v7();
    let reuse = json!({"id":second,"name":"Preview","configuration":{"job":{"provider":"netlify","site_id":"site","context":"deploy-preview"},"secret":reference}});
    h.write(Method::POST, &path, &alice, reuse)
        .await
        .error_for_status()
        .unwrap();
    assert_eq!(
        current(&h.server, org, second, 0)
            .await
            .unwrap()
            .authorization,
        Some(account)
    );
    assert_eq!(vault::list(&h.server, org).await.unwrap().len(), 1);
    let wrong = json!({"id":Uuid::now_v7(),"name":"Other","configuration":{"job":{"provider":"render","service_id":"srv-web"},"secret":reference}});
    assert_eq!(
        h.write(Method::POST, &path, &alice, wrong).await.status(),
        StatusCode::CONFLICT
    );
    assert!(
        h.write(
            Method::PUT,
            &url,
            &alice,
            json!({"name":"Site","expected":0,"secret":"fixture-bypass"})
        )
        .await
        .status()
        .is_client_error()
    );

    *h.provider.mode.lock().await = "member".into();
    let bob = h.login().await;
    assert!(
        h.write(Method::POST, &accounts, &bob, update.clone())
            .await
            .status()
            .is_client_error()
    );
    assert!(
        h.write(
            Method::POST,
            &format!("{url}/test"),
            &bob,
            json!({"expected":0})
        )
        .await
        .status()
        .is_client_error()
    );
    h.write(Method::POST, &accounts, &alice, update.clone())
        .await
        .error_for_status()
        .unwrap();
    assert_eq!(
        h.write(Method::POST, &accounts, &alice, update)
            .await
            .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        h.write(Method::POST, &path, &alice, setup).await.status(),
        StatusCode::CONFLICT
    );
    let after = current(&h.server, org, id, 1).await.unwrap();
    assert_eq!(before.revision, after.revision);
    let other = current(&h.server, org, second, 1).await.unwrap();
    assert!(configuration(&h.server, org, &other).await.unwrap().secret == "fixture-rotated");
    let stale = json!({"provider":"netlify","secret":reference});
    assert_eq!(
        h.write(Method::POST, &format!("{path}/resources"), &alice, stale)
            .await
            .status(),
        StatusCode::CONFLICT
    );
    h.write(
        Method::PUT,
        &url,
        &alice,
        json!({"name":"Production","expected":1}),
    )
    .await
    .error_for_status()
    .unwrap();
    let list = h.json(&path, &alice).await;
    assert_eq!(list["items"][0]["name"], "Production");
    assert!(!list.to_string().contains("fixture-"));
    let config = configuration(&h.server, org, &after).await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let handler = |headers: HeaderMap| async move {
            assert!(headers["authorization"] == "Bearer fixture-rotated");
            Json(json!([{"name":"Docs","id":"site","private":"hidden"}]))
        };
        axum::serve(
            listener,
            Router::new().route("/api.netlify.com/api/v1/sites", get(handler)),
        )
        .await
        .unwrap()
    });
    let report = deployments::tests::FIXTURE
        .scope(origin, inspect(&h.server, config, None))
        .await
        .unwrap();
    assert_eq!(
        report,
        json!({"items":[{"name":"Docs","id":"site"}],"selected":"site"})
    );
    let revoke = json!({"action":"revoke","id":account,"expected":1,"jobs":[id,second]});
    h.write(Method::POST, &accounts, &alice, revoke)
        .await
        .error_for_status()
        .unwrap();
    assert!(entries(&h.server, org).await.unwrap().is_empty());
    assert!(configuration(&h.server, org, &other).await.is_err());
    task.abort();
    h.close().await;
}
