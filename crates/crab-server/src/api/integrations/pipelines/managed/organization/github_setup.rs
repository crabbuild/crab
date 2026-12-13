//! Register a private GitHub App, then bind a selected result or workflow.
use super::*;
use crate::config::{pinned, valid_repository_component};
use github::api_request;
use jsonwebtoken::EncodingKey;
use reqwest::Method;

#[derive(Deserialize, Serialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub(super) enum Purpose {
    GithubActions,
    GithubChecks,
}

#[derive(Deserialize)]
#[serde(tag = "step", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Step {
    Register {
        code: String,
        provider: Purpose,
    },
    Repositories {
        state: String,
    },
    Choices {
        state: String,
        repository_id: u64,
        github_app: Option<String>,
        sample_branch: Option<String>,
    },
}

#[derive(Deserialize, Serialize)]
struct Registration {
    id: u64,
    slug: String,
    pem: String,
}

#[derive(Deserialize)]
struct Installation {
    id: u64,
    app_id: u64,
}

#[derive(Deserialize)]
struct Repositories {
    repositories: Vec<Repo>,
}

#[derive(Deserialize, Serialize)]
struct Repo {
    id: u64,
    full_name: String,
    default_branch: String,
    private: bool,
}

pub(super) async fn setup(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(org): Path<Uuid>,
    Json(input): Json<Step>,
) -> Result<Json<Value>> {
    let actor = owner(&server, &principal, org).await?;
    let response = exchange(&server, org, actor, input).await?;
    owner(&server, &principal, org).await?;
    Ok(Json(response))
}

async fn api<T: serde::de::DeserializeOwned>(request: reqwest::RequestBuilder) -> Result<T> {
    http::send(request).await.map_err(|_| Error::Invalid(
        "GitHub could not complete setup. Check App installation, permissions and repository access.",
    ))
}

impl Registration {
    fn jwt(&self) -> Result<String> {
        let invalid = |_| Error::Invalid("GitHub App key unavailable");
        let key = EncodingKey::from_rsa_pem(self.pem.as_bytes()).map_err(invalid)?;
        github::jwt(self.id, &key)
            .map_err(|_| Error::Invalid("Could not authenticate the GitHub App"))
    }
}

async fn exchange(server: &Server, org: Uuid, actor: Uuid, input: Step) -> Result<Value> {
    key(server)?;
    let client = http::client().map_err(|_| Error::CellContract("GitHub client unavailable"))?;
    let (state, selection) = match input {
        Step::Register { code, provider } => {
            if !valid_repository_component(&code) {
                return Err(Error::Invalid("Invalid GitHub App registration code"));
            }
            let app: Registration = api(api_request(
                &client,
                Method::POST,
                &format!("app-manifests/{code}/conversions"),
            ))
            .await?;
            if !valid_repository_component(&app.slug)
                || app::number(app.id).is_err()
                || app.pem.len() > 16384
            {
                return Err(Error::Invalid("Invalid GitHub App registration"));
            }
            app.jwt()?;
            let state = issue(server, org, actor, b"github-app", (provider, &app))?;
            return Ok(json!({"state":state,"slug":app.slug}));
        }
        Step::Repositories { state } => (state, None),
        Step::Choices {
            state,
            repository_id,
            github_app,
            sample_branch,
        } => (state, Some((repository_id, github_app, sample_branch))),
    };
    let (purpose, app): (Purpose, Registration) = read(server, org, actor, b"github-app", &state)?;
    let jwt = app.jwt()?;
    let installations: Vec<Installation> =
        api(api_request(&client, Method::GET, "app/installations").bearer_auth(&jwt)).await?;
    // The private manifest permits installation only on the App owner's account.
    let [installation] = installations.as_slice() else {
        return Err(Error::Invalid(
            "Install the private App on one account, then refresh repositories.",
        ));
    };
    if installation.app_id != app.id || app::number(installation.id).is_err() {
        return Err(Error::Invalid(
            "GitHub returned a different App installation",
        ));
    }
    #[derive(Deserialize)]
    struct Token {
        token: String,
    }
    let mint = || {
        api_request(
            &client,
            Method::POST,
            &format!("app/installations/{}/access_tokens", installation.id),
        )
        .bearer_auth(&jwt)
    };
    let metadata: Token = api(mint().json(&json!({"permissions":{"metadata":"read"}}))).await?;
    let page: Repositories = api(
        api_request(&client, Method::GET, "installation/repositories")
            .query(&[("per_page", "50")])
            .bearer_auth(metadata.token),
    )
    .await?;
    // Re-read the installation on selection. Never trust repository names or branch pins from the browser.
    let mut repos = page.repositories.into_iter().take(50).filter(|repo| {
        (repo.private || matches!(purpose, Purpose::GithubChecks))
            && results::valid_repository(&repo.full_name)
            && app::number(repo.id).is_ok()
            && crate::config::valid_repository_branch(&repo.default_branch)
    });
    let Some((id, slug, sample_branch)) = selection else {
        return Ok(json!({"repositories":repos.collect::<Vec<_>>()}));
    };
    let repo = repos
        .find(|repo| repo.id == id)
        .ok_or(Error::Invalid("Select a repository accessible to the App"))?;
    if matches!(purpose, Purpose::GithubActions) && sample_branch.is_some() {
        return Err(Error::Invalid("Only GitHub Checks accepts a sample branch"));
    }
    let permissions = match purpose {
        Purpose::GithubActions => json!({"contents":"read","actions":"read"}),
        Purpose::GithubChecks => json!({"contents":"read","checks":"read"}),
    };
    let token: Token =
        api(mint().json(&json!({"repository_ids":[id],"permissions":permissions}))).await?;
    let get = |suffix: &str| {
        api_request(
            &client,
            Method::GET,
            &format!("repos/{}/{suffix}", repo.full_name),
        )
        .bearer_auth(&token.token)
    };
    #[derive(Deserialize)]
    struct Commit {
        sha: String,
    }
    #[derive(Deserialize)]
    struct Branch {
        name: String,
        commit: Commit,
    }
    // Branch tips only supply check names and publishers. Never use a
    // user-selected sample as the control revision for a dispatched job.
    let branch = sample_branch.as_deref().unwrap_or(&repo.default_branch);
    let mut branches = Vec::new();
    let mut sample = None;
    if matches!(purpose, Purpose::GithubChecks) {
        let page: Vec<Branch> = api(get("branches").query(&[("per_page", "50")])).await?;
        branches.push(repo.default_branch.clone());
        for row in page.into_iter().take(50) {
            if !pinned(&row.name, &row.commit.sha) {
                continue;
            }
            if row.name == branch {
                sample = Some(row.commit);
            }
            if row.name != repo.default_branch {
                branches.push(row.name);
            }
        }
    }
    let head = match sample {
        Some(commit) => commit,
        // The default can fall outside the first page on a busy mirror.
        None if branch == repo.default_branch => {
            let commits: Vec<Commit> =
                api(get("commits").query(&[("sha", branch), ("per_page", "1")])).await?;
            commits
                .into_iter()
                .next()
                .filter(|c| pinned(branch, &c.sha))
                .ok_or(Error::Invalid("No commit found on the default branch"))?
        }
        None => return Err(Error::Invalid("Choose an available sample branch")),
    };
    let items = match purpose {
        Purpose::GithubActions => {
            #[derive(Deserialize)]
            struct Workflows {
                workflows: Vec<Workflow>,
            }
            #[derive(Deserialize)]
            struct Workflow {
                id: u64,
                name: String,
                state: String,
            }
            let page: Workflows =
                api(get("actions/workflows").query(&[("per_page", "50")])).await?;
            page.workflows
                .into_iter()
                .take(50)
                .filter(|w| w.state == "active" && app::number(w.id).is_ok())
                .map(|w| Resource {
                    id: w.id,
                    name: w.name,
                })
                .collect()
        }
        Purpose::GithubChecks => {
            results::resources(
                results::Mirror::Github(repo.full_name.clone(), slug.clone()),
                &head.sha,
                &token.token,
            )
            .await?
        }
    };
    let mut choices = Vec::new();
    for item in items {
        let job = match purpose {
            Purpose::GithubActions => Job::GithubActions(GitHubActionsJob {
                app_id: app.id,
                installation: installation.id,
                repository: repo.full_name.clone(),
                repository_id: repo.id,
                workflow: item.id,
                branch: repo.default_branch.clone(),
                commit: head.sha.clone(),
            }),
            Purpose::GithubChecks => Job::GithubChecks(results::GithubChecks {
                repository: repo.full_name.clone(),
                app_id: item.id,
                github_app: slug.clone(),
                check_name: item.name.clone(),
                reader: Some(github::Installation {
                    app_id: app.id,
                    installation: installation.id,
                    repository_id: repo.id,
                }),
            }),
        };
        let config = Configuration {
            policies: vec![],
            job,
            secret: app.pem.clone(),
        };
        let grant = issue(server, org, actor, b"setup-choice", config)?;
        choices.push(json!({"name":item.name,"id":item.id,"grant":grant}));
    }
    Ok(json!({"choices":choices,"branches":branches,"branch":branch,"sha":head.sha}))
}

#[cfg(test)]
#[tokio::test]
async fn github_manifest_binds_discovery_and_saved_targets_to_the_authorizing_owner() {
    use crate::tests::http::Harness;
    let h = Harness::with_pipelines(|_| async { Pipelines::default() }).await;
    let (org, alice, bob) = crate::tests::http::organizations::bootstrap(&h).await;
    let session = h.login().await;
    let key = std::process::Command::new("openssl")
        .args(["genpkey", "-algorithm", "RSA"])
        .output()
        .unwrap();
    assert!(key.status.success());
    let pem = String::from_utf8(key.stdout).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let handler = move |request: axum::extract::Request| {
        let pem = pem.clone();
        async move {
            let path = request
                .uri()
                .path()
                .strip_prefix("/api.github.com/")
                .unwrap()
                .to_owned();
            let sha = "a".repeat(40);
            Json(match path.as_str() {
                "app-manifests/code/conversions" => {
                    json!({"id":7,"slug":"demo","pem":pem,"client_secret":"unused"})
                }
                "app/installations" => json!([{"id":8,"app_id":7}]),
                "app/installations/8/access_tokens" => {
                    let bytes = axum::body::to_bytes(request.into_body(), 2048)
                        .await
                        .unwrap();
                    let input: Value = serde_json::from_slice(&bytes).unwrap();
                    if input["permissions"]["metadata"].is_null() {
                        assert_eq!(input["repository_ids"], json!([42]));
                        assert_ne!(input["permissions"]["actions"], "write");
                    }
                    json!({"token":"fixture-token"})
                }
                "installation/repositories" => json!({"repositories":[
                    {"id":42,"full_name":"team/ci","private":true,"default_branch":"main"},
                    {"id":43,"full_name":"team/public","private":false,"default_branch":"main"}
                ]}),
                "repos/team/ci/commits" => json!([{"sha":sha}]),
                "repos/team/ci/branches" => json!([
                    {"name":"feature/ui","commit":{"sha":"b".repeat(40)}},
                    {"name":"broken","commit":{"sha":"HEAD"}}
                ]),
                path if path == format!("repos/team/ci/commits/{}/check-runs", "b".repeat(40)) => {
                    json!({"total_count":2,"check_runs":[
                        {"id":15,"app":{"id":21,"slug":"other"},"head_sha":"b".repeat(40),"name":"Visual","status":"completed","conclusion":"success"},
                        {"id":16,"app":{"id":22,"slug":"chromatic-com"},"head_sha":"b".repeat(40),"name":"Visual","status":"completed","conclusion":"success"}
                    ]})
                }
                "repos/team/ci/actions/workflows" => {
                    json!({"workflows":[{"id":13,"state":"active","name":"CI"}]})
                }
                path if path == format!("repos/team/ci/commits/{sha}/check-runs") => {
                    json!({"total_count":1,"check_runs":[
                        {"id":14,"app":{"id":13,"slug":"socket-security"},"head_sha":sha,"name":"CI","status":"completed","conclusion":"success"}
                    ]})
                }
                _ => panic!("unexpected GitHub request"),
            })
        }
    };
    let task = tokio::spawn(async move {
        axum::serve(listener, Router::new().fallback(handler))
            .await
            .unwrap()
    });
    deployments::tests::FIXTURE
        .scope(origin, async {
            for provider in [Purpose::GithubActions, Purpose::GithubChecks] {
                let run = |actor, step| exchange(&h.server, org, actor, step);
                let start = run(
                    alice,
                    Step::Register {
                        code: "code".into(),
                        provider,
                    },
                )
                .await
                .unwrap();
                assert!(!start.to_string().contains("PRIVATE KEY"));
                let state = start["state"].as_str().unwrap().to_owned();
                assert!(
                    run(
                        bob,
                        Step::Repositories {
                            state: state.clone()
                        }
                    )
                    .await
                    .is_err()
                );
                let repos = run(
                    alice,
                    Step::Repositories {
                        state: state.clone(),
                    },
                )
                .await
                .unwrap();
                let actions = matches!(provider, Purpose::GithubActions);
                assert_eq!(
                    repos["repositories"].as_array().unwrap().len(),
                    if actions { 1 } else { 2 }
                );
                let select = |id| Step::Choices {
                    state: state.clone(),
                    repository_id: id,
                    github_app: (!actions).then(|| "socket-security".into()),
                    sample_branch: None,
                };
                assert!(run(alice, select(99)).await.is_err());
                let targets = run(alice, select(42)).await.unwrap();
                assert!(!targets.to_string().contains("PRIVATE KEY"));
                let sample = |branch: &str| Step::Choices {
                    state: state.clone(),
                    repository_id: 42,
                    github_app: Some("chromatic-com".into()),
                    sample_branch: Some(branch.to_owned()),
                };
                if actions {
                    assert!(run(alice, sample("feature/ui")).await.is_err());
                } else {
                    assert_eq!(targets["branches"], json!(["main", "feature/ui"]));
                    assert!(run(alice, sample("missing")).await.is_err());
                    let visual = run(alice, sample("feature/ui")).await.unwrap();
                    assert_eq!(visual["sha"], "b".repeat(40));
                    assert_eq!(visual["choices"].as_array().unwrap().len(), 1);
                    let choice = &visual["choices"][0];
                    assert_eq!(choice["id"], 22);
                    let config: Configuration = read(
                        &h.server,
                        org,
                        alice,
                        b"setup-choice",
                        choice["grant"].as_str().unwrap(),
                    )
                    .unwrap();
                    let Job::GithubChecks(job) = config.job else {
                        panic!()
                    };
                    assert_eq!(job.github_app.as_deref(), Some("chromatic-com"));
                    assert_eq!(job.check_name, "Visual");
                }
                let grant = targets["choices"][0]["grant"].as_str().unwrap();
                assert!(
                    read::<Configuration>(&h.server, org, bob, b"setup-choice", grant).is_err()
                );
                assert!(
                    read::<Configuration>(&h.server, Uuid::now_v7(), alice, b"setup-choice", grant)
                        .is_err()
                );
                let config: Configuration =
                    read(&h.server, org, alice, b"setup-choice", grant).unwrap();
                if let Job::GithubActions(job) = &config.job {
                    assert_eq!(
                        (
                            job.app_id,
                            job.installation,
                            job.repository_id,
                            job.workflow
                        ),
                        (7, 8, 42, 13)
                    );
                    assert_eq!(job.commit, "a".repeat(40));
                } else {
                    let Source::Results(reader) = config.adapter(&h.server).unwrap() else {
                        panic!()
                    };
                    reader.inspect(Some(&"a".repeat(40))).await.unwrap();
                }
                let path = format!("/api/organizations/{org}/integrations");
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
                let body: Value = response.json().await.unwrap();
                assert_eq!(body["ci_token"].is_string(), actions);
            }
        })
        .await;
    task.abort();
    h.close().await;
}
