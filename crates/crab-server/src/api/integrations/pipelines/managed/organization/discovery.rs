//! Each selection carries an encrypted, owner-bound continuation. Only the
//! first request needs the API token and only final choices can be saved.
use super::*;
use deployments::Account;

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub(super) enum Step {
    Start {
        provider: Provider,
        secret: vault::Access,
        organization: Option<String>,
    },
    Select {
        state: String,
    },
}

#[derive(Serialize, Deserialize)]
enum Scope {
    CirclePipeline(String, Uuid),
    BitriseApp(String),
    GitlabControl(Resource),
    GitlabMirror(u64),
    GitlabCommit(u64, String),
    AzureProject(String, Uuid),
    AzurePipeline(String, Uuid, Resource),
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
    match input {
        Step::Start {
            provider,
            secret,
            organization,
        } => {
            let picker = Picker::new(server, org, actor, provider, secret).await?;
            picker.start(provider, organization).await
        }
        Step::Select { state } => {
            let (provider, access, scope) = read(server, org, actor, b"setup-scope-v2", &state)?;
            Picker::new(server, org, actor, provider, access)
                .await?
                .select(scope)
                .await
        }
    }
}

struct Picker<'a> {
    server: &'a Server,
    org: Uuid,
    actor: Uuid,
    provider: Provider,
    access: vault::Access,
    secret: String,
}

impl<'a> Picker<'a> {
    async fn new(
        server: &'a Server,
        org: Uuid,
        actor: Uuid,
        provider: Provider,
        access: vault::Access,
    ) -> Result<Self> {
        let secret = access.token(server, org, actor, provider).await?;
        if !http::valid_token(&secret) {
            return Err(Error::Invalid("Enter a provider API token"));
        }
        Ok(Self {
            server,
            org,
            actor,
            provider,
            access,
            secret,
        })
    }
}

impl Picker<'_> {
    fn next(&self, label: String, scope: Scope) -> Result<Value> {
        let state = issue(
            self.server,
            self.org,
            self.actor,
            b"setup-scope-v2",
            (self.provider, &self.access, scope),
        )?;
        Ok(json!({"label":label,"state":state}))
    }

    fn grant(&self, job: Job) -> Result<String> {
        let config = Configuration {
            job,
            secret: self.access.clone(),
            policies: vec![],
        };
        issue(
            self.server,
            self.org,
            self.actor,
            b"setup-choice-v2",
            config,
        )
    }

    fn target(&self, label: String, name: &str, job: Job) -> Result<Value> {
        Ok(json!({"label":label,"name":name,"grant":self.grant(job)?}))
    }

    async fn start(&self, provider: Provider, organization: Option<String>) -> Result<Value> {
        if organization.is_some() && provider != Provider::AzurePipelines {
            return Err(Error::Invalid(
                "Only Azure Pipelines accepts an organization name",
            ));
        }
        let mut items = Vec::new();
        let kind = match provider {
            Provider::Circleci => {
                for (label, slug, id) in workflows::pipelines(&self.secret).await? {
                    items.push(self.next(label, Scope::CirclePipeline(slug, id))?);
                }
                "sample_pipeline"
            }
            Provider::Bitrise => {
                for app in workflows::apps(&self.secret).await? {
                    let label = format!("{} ({})", app.title, app.slug);
                    items.push(self.next(label, Scope::BitriseApp(app.slug))?);
                }
                "app"
            }
            Provider::Vercel => return self.deployments(Account::VercelTeams).await,
            Provider::CloudflarePages => {
                return self.deployments(Account::CloudflareAccounts).await;
            }
            Provider::Render => return self.deployments(Account::Render).await,
            Provider::Buildkite => {
                for row in buildkite::organizations(&self.secret).await? {
                    let label = format!("{} ({})", row.name, row.slug);
                    items.push(self.next(label, Scope::Organization(row.slug))?);
                }
                "organization"
            }
            Provider::Gitlab | Provider::GitlabStatus => {
                for project in gitlab::resources(&self.secret).await? {
                    let label = format!("{} (#{})", project.name, project.id);
                    let scope = if provider == Provider::Gitlab {
                        Scope::GitlabControl(project)
                    } else {
                        Scope::GitlabMirror(project.id)
                    };
                    items.push(self.next(label, scope)?);
                }
                "project"
            }
            Provider::AzurePipelines => {
                let organization = organization
                    .ok_or(Error::Invalid("Enter an Azure DevOps organization name"))?;
                for project in azure::projects(&organization, &self.secret).await? {
                    items.push(self.next(
                        project.name,
                        Scope::AzureProject(organization.clone(), project.id),
                    )?);
                }
                "project"
            }
            _ => return Err(Error::Invalid("Choose a supported setup provider")),
        };
        Ok(json!({"kind":kind,"items":items}))
    }

    async fn select(&self, scope: Scope) -> Result<Value> {
        let mut items = Vec::new();
        let kind = match scope {
            Scope::CirclePipeline(project_slug, id) => {
                for workflow in workflows::circle_names(&self.secret, &project_slug, id).await? {
                    let job = workflows::Circle {
                        project_slug: project_slug.clone(),
                        workflow: workflow.clone(),
                    };
                    items.push(self.target(workflow.clone(), &workflow, Job::Circleci(job))?);
                }
                "workflow"
            }
            Scope::BitriseApp(app_slug) => {
                for workflow in workflows::bitrise_names(&self.secret, &app_slug).await? {
                    let job = workflows::Bitrise {
                        app_slug: app_slug.clone(),
                        workflow: workflow.clone(),
                    };
                    items.push(self.target(workflow.clone(), &workflow, Job::Bitrise(job))?);
                }
                "workflow"
            }
            Scope::Team(team) => return self.deployments(Account::Vercel(team)).await,
            Scope::Account(id) => return self.deployments(Account::CloudflarePages(id)).await,
            Scope::GitlabControl(project) => {
                for job in gitlab::branches(project.id, &self.secret, true).await? {
                    let label = format!("{} · {}", job.branch, job.commit);
                    items.push(self.target(label, &project.name, Job::Gitlab(job))?);
                }
                "control_branch"
            }
            Scope::GitlabMirror(id) => {
                for job in gitlab::branches(id, &self.secret, false).await? {
                    let label = format!("{} · {}", job.branch, job.commit);
                    items.push(self.next(label, Scope::GitlabCommit(id, job.commit))?);
                }
                "sample_branch"
            }
            Scope::GitlabCommit(project_id, sha) => {
                // The sample identifies the publisher. Runs must read their own target SHA.
                let mirror = results::Mirror::Gitlab(project_id);
                for row in results::resources(mirror, &sha, &self.secret).await? {
                    let label = format!("{} (author #{})", row.name, row.id);
                    let job = results::GitlabStatus {
                        project_id,
                        author_id: row.id,
                        status_name: row.name.clone(),
                    };
                    items.push(self.target(label, &row.name, Job::GitlabStatus(job))?);
                }
                "status"
            }
            Scope::AzureProject(org, project) => {
                for pipeline in azure::resources(&org, &project.to_string(), &self.secret).await? {
                    let label = format!("{} (#{})", pipeline.name, pipeline.id);
                    items.push(
                        self.next(label, Scope::AzurePipeline(org.clone(), project, pipeline))?,
                    );
                }
                "pipeline"
            }
            Scope::AzurePipeline(org, project, pipeline) => {
                for (number, job) in
                    azure::revisions(&org, project, pipeline.id, &self.secret).await?
                {
                    let label = format!("#{number} · {} · {}", job.branch, job.commit);
                    items.push(self.target(label, &pipeline.name, Job::AzurePipelines(job))?);
                }
                "revision"
            }
            Scope::Organization(slug) => {
                for pipeline in buildkite::pipelines(&slug, &self.secret).await? {
                    let label = format!("{} ({})", pipeline.name, pipeline.slug);
                    items.push(self.next(label, Scope::Pipeline(slug.clone(), pipeline))?);
                }
                "pipeline"
            }
            Scope::Pipeline(org_slug, pipeline) => {
                for (number, job) in
                    buildkite::revisions(&org_slug, &pipeline, &self.secret).await?
                {
                    let label = format!("#{number} · {} · {}", job.branch, job.commit);
                    items.push(self.target(label, &pipeline.name, Job::Buildkite(job))?);
                }
                "revision"
            }
        };
        Ok(json!({"kind":kind,"items":items}))
    }

    async fn deployments(&self, account: Account) -> Result<Value> {
        let kind = match account {
            Account::VercelTeams => "team",
            Account::CloudflareAccounts => "account",
            Account::Render => "service",
            _ => "project",
        };
        let mut items = Vec::new();
        for deployments::Resource { id, name } in account.list(&self.secret).await? {
            let label = if name == id {
                name.clone()
            } else {
                format!("{name} ({id})")
            };
            let project = |job: &dyn Fn(String) -> Job| -> Result<Value> {
                let grant = |environment: &str| self.grant(job(environment.into()));
                Ok(
                    json!({"label":label,"name":name,"grant":grant("preview")?,"production":grant("production")?}),
                )
            };
            let item = match &account {
                Account::VercelTeams => self.next(label, Scope::Team(id))?,
                Account::CloudflareAccounts => self.next(label, Scope::Account(id))?,
                Account::Render => self.target(
                    label,
                    &name,
                    Job::Render(deployments::Render { service_id: id }),
                )?,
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
    let project = Uuid::now_v7();
    let handler = move |headers: HeaderMap, uri: axum::http::Uri| async move {
        if uri.path().starts_with("/circleci.com/") {
            assert_eq!(headers["circle-token"], "fixture-token");
        } else if uri.path().starts_with("/api.bitrise.io/") {
            assert_eq!(headers["authorization"], "fixture-token");
        } else if uri.path().starts_with("/gitlab.com/") {
            assert_eq!(headers["private-token"], "fixture-token");
        } else if uri.path().starts_with("/dev.azure.com/") {
            assert_eq!(
                headers["authorization"],
                format!("Basic {}", STANDARD.encode(":fixture-token"))
            );
        } else {
            assert_eq!(headers["authorization"], "Bearer fixture-token");
        }
        Json(match uri.path() {
            "/circleci.com/api/v2/pipeline" => json!({"items":[
                {"project_slug":"gh/team/repo","number":7,"id":pipeline,"trigger_parameters":"private"},
                {"project_slug":"gh/team/..","number":8,"id":pipeline}
            ]}),
            path if path == format!("/circleci.com/api/v2/pipeline/{pipeline}/workflow") => {
                json!({"items":[{"project_slug":"gh/team/repo","pipeline_id":pipeline,"id":project,"name":"test","status":"success"}]})
            }
            "/api.bitrise.io/v0.1/apps" => json!({"data":[
                {"slug":"app-id","title":"iOS","repo_url":"private"},
                {"slug":"../other","title":"Invalid"}
            ]}),
            "/api.bitrise.io/v0.1/apps/app-id/build-workflows" => json!({"data":["iOS","iOS",""]}),
            "/gitlab.com/api/v4/projects" => {
                assert_eq!(uri.query(), Some("membership=true&simple=true&per_page=50"));
                json!([{"id":17,"path_with_namespace":"group/ci","description":"private"}])
            }
            "/gitlab.com/api/v4/projects/17/repository/branches" => json!([
                {"name":"main","protected":true,"commit":{"id":"a".repeat(40),"message":"private"}},
                {"name":"invalid","protected":true,"commit":{"id":"HEAD"}},
                {"name":"feature","protected":false,"commit":{"id":"b".repeat(40)}}
            ]),
            path if path
                == format!(
                    "/gitlab.com/api/v4/projects/17/repository/commits/{}/statuses",
                    "a".repeat(40)
                ) =>
            {
                let status = |sha: char| json!({"id":19,"name":"lint","author":{"id":42,"email":"private"},"sha":sha.to_string().repeat(40),"status":"success"});
                json!([status('a'), status('a'), status('b')])
            }
            "/dev.azure.com/team/_apis/projects" => {
                json!({"value":[{"name":"Product Team","id":project,"description":"private"}]})
            }
            path if path == format!("/dev.azure.com/team/{project}/_apis/pipelines") => {
                json!({"value":[{"name":"Build","id":21},{"name":"Invalid","id":0}]})
            }
            path if path == format!("/dev.azure.com/team/{project}/_apis/build/builds") => {
                assert!(
                    uri.query()
                        .unwrap()
                        .contains("definitions=21&statusFilter=completed&resultFilter=succeeded")
                );
                let build = |id, definition, branch, result| json!({"id":5,"definition":{"id":definition},"project":{"id":id,"name":"Product Team"},"sourceBranch":branch,"sourceVersion":"c".repeat(40),"status":"completed","result":result});
                json!({"value":[
                    build(project,21,"refs/heads/main","succeeded"),
                    build(project,22,"refs/heads/main","succeeded"),
                    build(Uuid::now_v7(),21,"refs/heads/main","succeeded"),
                    build(project,21,"refs/pull/1/merge","succeeded"),
                    build(project,21,"refs/heads/main","failed")
                ]})
            }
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
            Provider::Circleci,
            "sample_pipeline workflow",
            json!({"provider":"circleci","project_slug":"gh/team/repo","workflow":"test"}),
        ),
        (
            Provider::Bitrise,
            "app workflow",
            json!({"provider":"bitrise","app_slug":"app-id","workflow":"iOS"}),
        ),
        (
            Provider::Gitlab,
            "project control_branch",
            json!({"provider":"gitlab","project_id":17,"branch":"main","commit":"a".repeat(40)}),
        ),
        (
            Provider::GitlabStatus,
            "project sample_branch status",
            json!({"provider":"gitlab_status","project_id":17,"author_id":42,"status_name":"lint"}),
        ),
        (
            Provider::AzurePipelines,
            "project pipeline revision",
            json!({"provider":"azure_pipelines","organization":"team","project":project,"pipeline_id":21,"branch":"main","commit":"c".repeat(40)}),
        ),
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
    let cases_len = cases.len();
    let verify = async {
        for (provider, kinds, expected) in cases {
            let mut access = vault::Access::New("fixture-token".into());
            for attempt in 0..2 {
                let mut page = discover(
                    &h.server,
                    org,
                    alice,
                    Step::Start {
                        provider,
                        organization: (provider == Provider::AzurePipelines).then(|| "team".into()),
                        secret: access.clone(),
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
                    assert_eq!(
                        page["items"].as_array().unwrap().len(),
                        if kind == "sample_branch" { 2 } else { 1 }
                    );
                    let item = &page["items"][0];
                    if let Some(state) = item["state"].as_str() {
                        let step = || Step::Select {
                            state: state.to_owned(),
                        };
                        assert!(discover(&h.server, org, bob, step()).await.is_err());
                        assert!(
                            read::<Configuration>(&h.server, org, alice, b"setup-choice-v2", state)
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
                    let config: Configuration<vault::Access> =
                        read(&h.server, org, alice, b"setup-choice-v2", grant).unwrap();
                    assert_eq!(serde_json::to_value(config.job).unwrap(), expected);
                    assert_eq!(
                        matches!(config.secret, vault::Access::Saved(_)),
                        attempt == 1
                    );
                    let name = format!("{}-{attempt}", provider.id());
                    let input = json!({"id":Uuid::now_v7(),"name":name,"setup_grant":grant});
                    let response = h
                        .write(Method::POST, &path, &session, input)
                        .await
                        .error_for_status()
                        .unwrap();
                    let saved: Value = response.json().await.unwrap();
                    assert_eq!(
                        saved["ci_token"].is_string(),
                        matches!(
                            provider,
                            Provider::Buildkite | Provider::Gitlab | Provider::AzurePipelines
                        )
                    );
                }
                let latest = vault::list(&h.server, org).await.unwrap().pop().unwrap();
                access = vault::Access::Saved(vault::Reference::from(&latest));
            }
        }
    };
    deployments::tests::FIXTURE.scope(origin, verify).await;
    let saved = entries(&h.server, org).await.unwrap();
    assert_eq!(saved.len(), cases_len * 2);
    assert_eq!(vault::list(&h.server, org).await.unwrap().len(), cases_len);
    for entry in saved {
        let reference = entry.authorization.unwrap();
        let loaded =
            vault::configuration(&h.server, org, entry.id, &entry.revision, Some(reference))
                .await
                .unwrap();
        assert!(loaded.secret == "fixture-token");
    }
    task.abort();
    h.close().await;
}
