use super::*;

async fn current(server: &Server, org: Uuid, id: Uuid, version: u64) -> Result<Entry> {
    entries(server, org)
        .await?
        .into_iter()
        .find(|entry| entry.id == id && entry.version == version)
        .ok_or(Error::Conflict)
}

async fn configuration(server: &Server, org: Uuid, entry: &Entry) -> Result<Configuration> {
    let sealed = server
        .cells()
        .ok_or(Error::CellUnavailable)?
        .query::<Encrypted>(target(org)?, None, entry.id)
        .await
        .map_err(read_error)?
        .output
        .ok_or(Error::Conflict)?;
    decrypt(&key(server)?, &aad(org, entry.id, &entry.revision), &sealed)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Update {
    expected: u64,
    name: String,
    secret: Option<String>,
}

pub(super) async fn update(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((org, id)): Path<(Uuid, Uuid)>,
    Json(input): Json<Update>,
) -> Result<Json<Value>> {
    let actor = owner(&server, &principal, org).await?;
    let expected = input.expected;
    let entry = current(&server, org, id, expected).await?;
    let sealed = if let Some(secret) = input.secret {
        let mut config = configuration(&server, org, &entry).await?;
        config.secret = if entry.provider == Provider::Netlify {
            netlify::resolve(&server, org, actor, secret)?
        } else {
            secret
        };
        let bytes = serde_json::to_vec(&config)?;
        config.adapter(&server)?;
        Some(encrypt(
            &key(&server)?,
            &aad(org, id, &entry.revision),
            &bytes,
        )?)
    } else {
        None
    };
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
                sealed,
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
    let update = json!({"expected":0,"name":"Production","secret":"fixture-rotated"});
    *h.provider.mode.lock().await = "member".into();
    let bob = h.login().await;
    assert!(
        h.write(Method::PUT, &url, &bob, update.clone())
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
    h.write(Method::PUT, &url, &alice, update.clone())
        .await
        .error_for_status()
        .unwrap();
    assert_eq!(
        h.write(Method::PUT, &url, &alice, update).await.status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        h.write(Method::POST, &path, &alice, setup).await.status(),
        StatusCode::CONFLICT
    );
    let after = current(&h.server, org, id, 1).await.unwrap();
    assert_eq!(before.revision, after.revision);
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
    task.abort();
    h.close().await;
}
