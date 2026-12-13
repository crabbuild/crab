//! Each selection carries an encrypted, owner-bound continuation. Only the
//! first request needs the API token and only final choices can be saved.
use super::*;
use deployments::Account;

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub(super) enum Step {
    Start { provider: Provider, secret: String },
    Select { state: String },
}

#[derive(Serialize, Deserialize)]
enum Scope {
    Team(String),
    Account(String),
    Organization(String),
    Pipeline(String, buildkite::Project),
}

pub(super) async fn setup(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(org): Path<Uuid>,
    Json(input): Json<Step>,
) -> Result<Json<Value>> {
    let actor = owner(&server, &principal, org).await?;
    let page = discover(&server, org, actor, input).await?;
    owner(&server, &principal, org).await?;
    Ok(Json(page))
}

async fn discover(server: &Server, org: Uuid, actor: Uuid, input: Step) -> Result<Value> {
    let (secret, scope): (String, Scope) = match input {
        Step::Start { provider, secret } => {
            if !http::valid_token(&secret) {
                return Err(Error::Invalid("Enter a provider API token"));
            }
            let account = match provider {
                Provider::Vercel => Account::VercelTeams,
                Provider::CloudflarePages => Account::CloudflareAccounts,
                Provider::Render => Account::Render,
                Provider::Buildkite => {
                    let mut items = Vec::new();
                    for row in buildkite::organizations(&secret).await? {
                        let label = format!("{} ({})", row.name, row.slug);
                        let state = issue(
                            server,
                            org,
                            actor,
                            b"setup-scope",
                            (&secret, Scope::Organization(row.slug)),
                        )?;
                        items.push(json!({"label":label,"state":state}));
                    }
                    return Ok(json!({"kind":"organization","items":items}));
                }
                _ => return Err(Error::Invalid("Choose a supported setup provider")),
            };
            return deployments(server, org, actor, &secret, account).await;
        }
        Step::Select { state } => read(server, org, actor, b"setup-scope", &state)?,
    };
    let mut items = Vec::new();
    let kind = match scope {
        Scope::Team(team) => {
            return deployments(server, org, actor, &secret, Account::Vercel(team)).await;
        }
        Scope::Account(id) => {
            return deployments(server, org, actor, &secret, Account::CloudflarePages(id)).await;
        }
        Scope::Organization(slug) => {
            for pipeline in buildkite::pipelines(&slug, &secret).await? {
                let label = format!("{} ({})", pipeline.name, pipeline.slug);
                let state = issue(
                    server,
                    org,
                    actor,
                    b"setup-scope",
                    (&secret, Scope::Pipeline(slug.clone(), pipeline)),
                )?;
                items.push(json!({"label":label,"state":state}));
            }
            "pipeline"
        }
        Scope::Pipeline(org_slug, pipeline) => {
            for (number, job) in buildkite::revisions(&org_slug, &pipeline, &secret).await? {
                let label = format!("#{number} · {} · {}", job.branch, job.commit);
                let grant = choice(server, org, actor, &secret, Job::Buildkite(job))?;
                items.push(json!({"label":label,"name":pipeline.name,"grant":grant}));
            }
            "revision"
        }
    };
    Ok(json!({"kind":kind,"items":items}))
}

fn choice(server: &Server, org: Uuid, actor: Uuid, secret: &str, job: Job) -> Result<String> {
    let config = Configuration {
        job,
        secret: secret.to_owned(),
        policies: vec![],
    };
    issue(server, org, actor, b"setup-choice", config)
}

async fn deployments(
    server: &Server,
    org: Uuid,
    actor: Uuid,
    secret: &str,
    account: Account,
) -> Result<Value> {
    let kind = match account {
        Account::VercelTeams => "team",
        Account::CloudflareAccounts => "account",
        Account::Render => "service",
        _ => "project",
    };
    let mut items = Vec::new();
    for deployments::Resource { id, name } in account.list(secret).await? {
        let label = if name == id {
            name.clone()
        } else {
            format!("{name} ({id})")
        };
        let next = |scope| -> Result<Value> {
            let state = issue(server, org, actor, b"setup-scope", (secret, scope))?;
            Ok(json!({"label":label,"state":state}))
        };
        let project = |job: &dyn Fn(String) -> Job| -> Result<Value> {
            let grant =
                |environment: &str| choice(server, org, actor, secret, job(environment.into()));
            Ok(
                json!({"label":label,"name":name,"grant":grant("preview")?,"production":grant("production")?}),
            )
        };
        let item = match &account {
            Account::VercelTeams => next(Scope::Team(id))?,
            Account::CloudflareAccounts => next(Scope::Account(id))?,
            Account::Render => {
                let grant = choice(
                    server,
                    org,
                    actor,
                    secret,
                    Job::Render(deployments::Render { service_id: id }),
                )?;
                json!({"label":label,"name":name,"grant":grant})
            }
            Account::Vercel(team) => project(&|environment| {
                Job::Vercel(deployments::Vercel {
                    team_id: team.clone(),
                    project_id: id.clone(),
                    environment,
                })
            })?,
            Account::CloudflarePages(account) => project(&|environment| {
                Job::CloudflarePages(deployments::CloudflarePages {
                    account_id: account.clone(),
                    project: id.clone(),
                    environment,
                })
            })?,
            Account::Netlify => return Err(Error::Invalid("Use Netlify authorization")),
        };
        items.push(item);
    }
    Ok(json!({"kind":kind,"items":items}))
}

#[cfg(test)]
#[tokio::test]
async fn guided_selection_binds_provider_targets_to_the_owner_and_saves_only_final_grants() {
    use crate::tests::http::Harness;
    use reqwest::Method;
    let h = Harness::with_pipelines(|_| async { Pipelines::default() }).await;
    let (org, alice, bob) = crate::tests::http::organizations::bootstrap(&h).await;
    let session = h.login().await;
    let path = format!("/api/organizations/{org}/integrations");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let pipeline = Uuid::now_v7();
    let handler = move |headers: HeaderMap, uri: axum::http::Uri| async move {
        assert_eq!(headers["authorization"], "Bearer fixture-token");
        Json(match uri.path() {
            "/api.vercel.com/v2/teams" => {
                json!({"teams":[{"id":"team_ci","name":"Team","billing":"private"},{"id":"invalid","name":"Other"}]})
            }
            "/api.vercel.com/v10/projects" => {
                assert_eq!(uri.query(), Some("teamId=team_ci&limit=50"));
                json!({"projects":[{"id":"prj_docs","accountId":"team_ci","name":"docs","env":["private"]},{"id":"prj_other","accountId":"team_other","name":"other"}]})
            }
            "/api.cloudflare.com/client/v4/accounts" => {
                json!({"success":true,"result":[{"name":"Web","id":"a".repeat(32),"settings":"private"}]})
            }
            "/api.cloudflare.com/client/v4/accounts/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/pages/projects" =>
            {
                json!({"success":true,"result":[{"name":"pages"}]})
            }
            "/api.render.com/v1/services" => {
                json!([{"service":{"id":"srv-web","name":"Web","serviceDetails":"private"}}])
            }
            "/api.buildkite.com/v2/organizations" => {
                json!([{"name":"Team","slug":"team"},{"name":"Invalid","slug":"bad/path"}])
            }
            "/api.buildkite.com/v2/organizations/team/pipelines" => {
                json!([{"id":pipeline,"name":"CI","slug":"ci","default_branch":"main","configuration":"private"}])
            }
            "/api.buildkite.com/v2/organizations/team/pipelines/ci/builds" => {
                assert_eq!(
                    uri.query(),
                    Some("branch=main&state=passed&exclude_jobs=true&per_page=20")
                );
                let build = |id, branch, commit, blocked| json!({"number":7,"pipeline":{"id":id},"state":"passed","blocked":blocked,"branch":branch,"commit":commit,"env":"private"});
                json!([
                    build(pipeline, "main", "HEAD".to_owned(), false),
                    build(pipeline, "main", "b".repeat(40), true),
                    build(pipeline, "other", "b".repeat(40), false),
                    build(Uuid::now_v7(), "main", "b".repeat(40), false),
                    build(pipeline, "main", "c".repeat(40), false)
                ])
            }
            _ => panic!("unexpected request {uri}"),
        })
    };
    let task = tokio::spawn(async move {
        axum::serve(listener, Router::new().fallback(get(handler)))
            .await
            .unwrap()
    });
    let cases = [
        (
            Provider::Vercel,
            "team project",
            json!({"provider":"vercel","team_id":"team_ci","project_id":"prj_docs","environment":"production"}),
        ),
        (
            Provider::CloudflarePages,
            "account project",
            json!({"provider":"cloudflare_pages","account_id":"a".repeat(32),"project":"pages","environment":"production"}),
        ),
        (
            Provider::Render,
            "service",
            json!({"provider":"render","service_id":"srv-web"}),
        ),
        (
            Provider::Buildkite,
            "organization pipeline revision",
            json!({"provider":"buildkite","organization":"team","pipeline":"ci","pipeline_id":pipeline,"branch":"main","commit":"c".repeat(40)}),
        ),
    ];
    let verify = async {
        for (provider, kinds, expected) in cases {
            let mut page = discover(
                &h.server,
                org,
                alice,
                Step::Start {
                    provider,
                    secret: "fixture-token".into(),
                },
            )
            .await
            .unwrap();
            for kind in kinds.split_whitespace() {
                assert_eq!(page["kind"], kind);
                assert!(
                    !page.to_string().contains("private")
                        && !page.to_string().contains("fixture-token")
                );
                assert_eq!(page["items"].as_array().unwrap().len(), 1);
                let item = &page["items"][0];
                if let Some(state) = item["state"].as_str() {
                    let step = || Step::Select {
                        state: state.to_owned(),
                    };
                    assert!(discover(&h.server, org, bob, step()).await.is_err());
                    assert!(
                        read::<Configuration>(&h.server, org, alice, b"setup-choice", state)
                            .is_err()
                    );
                    page = discover(&h.server, org, alice, step()).await.unwrap();
                    continue;
                }
                let grant = item[if kind == "project" {
                    "production"
                } else {
                    "grant"
                }]
                .as_str()
                .unwrap();
                let config: Configuration =
                    read(&h.server, org, alice, b"setup-choice", grant).unwrap();
                assert_eq!(serde_json::to_value(config.job).unwrap(), expected);
                let response = h
                    .write(
                        Method::POST,
                        &path,
                        &session,
                        json!({"id":Uuid::now_v7(),"name":provider,"setup_grant":grant}),
                    )
                    .await
                    .error_for_status()
                    .unwrap();
                let saved: Value = response.json().await.unwrap();
                assert_eq!(
                    saved["ci_token"].is_string(),
                    provider == Provider::Buildkite
                );
            }
        }
    };
    deployments::tests::FIXTURE.scope(origin, verify).await;
    assert_eq!(entries(&h.server, org).await.unwrap().len(), 4);
    task.abort();
    h.close().await;
}
