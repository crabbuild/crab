use super::*;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Job {
    pub(super) organization: String,
    pub(super) project: String,
    pub(super) pipeline_id: u64,
    pub(super) branch: String,
    pub(super) commit: String,
}

pub(super) struct Azure {
    client: reqwest::Client,
    project: String,
    token: String,
    job: Job,
}

fn segment(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && !matches!(s, "." | "..")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

fn project_url(organization: &str, project: &str) -> Result<String> {
    if !segment(organization) || !segment(project) {
        return Err(Error::Invalid(
            "Enter an Azure DevOps organization and project slug or ID",
        ));
    }
    Ok(format!("https://dev.azure.com/{organization}/{project}"))
}

async fn list<T: serde::de::DeserializeOwned>(
    url: String,
    token: &str,
    query: &[(&str, &str)],
    message: &'static str,
) -> Result<Vec<T>> {
    #[derive(Deserialize)]
    struct Page<T> {
        value: Vec<T>,
    }
    let client = http::client().map_err(|_| Error::CellContract("Azure client unavailable"))?;
    let request = client
        .get(url)
        .basic_auth("", Some(token))
        .query(&[("api-version", "7.1"), ("$top", "50")])
        .query(query);
    #[cfg(test)]
    let request = deployments::tests::route(request);
    let mut page: Page<T> = http::send(request)
        .await
        .map_err(|_| Error::Invalid(message))?;
    page.value.truncate(50);
    Ok(page.value)
}

#[derive(Deserialize)]
pub(super) struct Project {
    pub id: Uuid,
    pub name: String,
}

pub(super) async fn projects(organization: &str, token: &str) -> Result<Vec<Project>> {
    if !segment(organization) {
        return Err(Error::Invalid("Enter an Azure DevOps organization name"));
    }
    let mut projects: Vec<Project> = list(
        format!("https://dev.azure.com/{organization}/_apis/projects"),
        token,
        &[],
        "Could not list Azure projects. Check the organization and Project and Team read access.",
    )
    .await?;
    projects.retain(|p| !p.id.is_nil() && valid_name(&p.name));
    Ok(projects)
}

fn valid_name(name: &str) -> bool {
    !name.trim().is_empty() && name.len() <= 256 && !name.chars().any(char::is_control)
}

pub(super) async fn resources(
    organization: &str,
    project: &str,
    token: &str,
) -> Result<Vec<managed::Resource>> {
    let project = project_url(organization, project)?;
    let mut rows: Vec<managed::Resource> = list(
        format!("{project}/_apis/pipelines"),
        token,
        &[],
        "Could not list Azure pipelines. Check the project and token access.",
    )
    .await?;
    rows.retain(|p| valid_pipeline(p.id) && valid_name(&p.name));
    Ok(rows)
}

fn valid_pipeline(id: u64) -> bool {
    (1..=i32::MAX as u64).contains(&id)
}

pub(super) async fn revisions(
    organization: &str,
    project: Uuid,
    pipeline_id: u64,
    token: &str,
) -> Result<Vec<(u64, Job)>> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Build {
        id: u64,
        definition: Pipeline,
        project: Project,
        status: String,
        result: Option<String>,
        source_branch: Option<String>,
        source_version: Option<String>,
    }
    let root = project_url(organization, &project.to_string())?;
    let rows: Vec<Build> = list(
        format!("{root}/_apis/build/builds"),
        token,
        &[
            ("definitions", &pipeline_id.to_string()),
            ("statusFilter", "completed"),
            ("resultFilter", "succeeded"),
        ],
        "Could not list Azure builds. Check Build read access.",
    )
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|build| {
            // A pull request merge ref or a tag is not a control branch.
            let branch = build
                .source_branch
                .as_deref()?
                .strip_prefix("refs/heads/")?;
            let commit = build.source_version?;
            if build.project.id != project
                || build.definition.id != pipeline_id
                || build.status != "completed"
                || build.result.as_deref() != Some("succeeded")
                || app::number(build.id).is_err()
                || !crate::config::pinned(branch, &commit)
            {
                return None;
            }
            Some((
                build.id,
                Job {
                    organization: organization.into(),
                    project: project.to_string(),
                    pipeline_id,
                    branch: branch.into(),
                    commit,
                },
            ))
        })
        .collect())
}

impl Azure {
    pub(super) fn new(job: Job, token: String) -> Result<Self> {
        let project = project_url(&job.organization, &job.project)?;
        if !valid_pipeline(job.pipeline_id)
            || !crate::config::pinned(&job.branch, &job.commit)
            || !http::valid_token(&token)
        {
            return Err(Error::Invalid(
                "Invalid Azure organization, project slug or ID, pipeline, control revision or token",
            ));
        }
        Ok(Self {
            client: http::client().map_err(|_| Error::CellContract("Azure client unavailable"))?,
            project,
            job,
            token,
        })
    }

    fn runs(&self) -> String {
        format!(
            "{}/_apis/pipelines/{}/runs",
            self.project, self.job.pipeline_id
        )
    }

    async fn run(
        &self,
        request: reqwest::RequestBuilder,
        expected: Option<u64>,
    ) -> std::result::Result<Observed, ProviderError> {
        let run: Run = http::send(
            request
                .basic_auth("", Some(&self.token))
                .query(&[("api-version", "7.1")]),
        )
        .await?;
        let source = run.resources.repositories.source;
        if run.pipeline.id != self.job.pipeline_id
            || source.version != self.job.commit
            || source.ref_name != format!("refs/heads/{}", self.job.branch)
            || app::number(run.id).is_err()
            || expected.is_some_and(|id| run.id != id)
        {
            return Err(ProviderError::Rejected);
        }
        use CheckConclusion::*;
        use CheckStatus::*;
        let (status, conclusion) = match (run.state.as_str(), run.result.as_deref()) {
            ("unknown", _) => (Queued, None),
            ("inProgress" | "canceling", _) => (InProgress, None),
            ("completed", Some("succeeded")) => (Completed, Some(Success)),
            ("completed", Some("failed")) => (Completed, Some(Failure)),
            ("completed", Some("canceled")) => (Completed, Some(Cancelled)),
            _ => (Completed, Some(ActionRequired)),
        };
        Ok(Observed {
            id: BuildId::Number(run.id),
            url: Some(format!(
                "{}/_build/results?buildId={}",
                self.project, run.id
            )),
            status,
            conclusion,
        })
    }
}

#[derive(Deserialize)]
struct Run {
    id: u64,
    resources: Resources,
    pipeline: Pipeline,
    state: String,
    result: Option<String>,
}
#[derive(Deserialize)]
struct Pipeline {
    id: u64,
}
#[derive(Deserialize)]
struct Resources {
    repositories: Repositories,
}
#[derive(Deserialize)]
struct Repositories {
    #[serde(rename = "self")]
    source: Source,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Source {
    ref_name: String,
    version: String,
}

#[async_trait::async_trait]
impl Adapter for Azure {
    fn provider(&self) -> Provider {
        Provider::AzurePipelines
    }
    fn label(&self) -> String {
        format!(
            "{}/{} #{} · {}",
            self.job.organization, self.job.project, self.job.pipeline_id, self.job.branch
        )
    }
    fn revision(&self) -> [u8; 32] {
        *blake3::hash(format!("{}\0{}", self.label(), self.job.commit).as_bytes()).as_bytes()
    }

    async fn start(&self, request: &Request) -> std::result::Result<Observed, ProviderError> {
        let variables: serde_json::Map<_, _> = request
            .variables()
            .map(|(key, value)| (key.to_owned(), json!({"value":value})))
            .collect();
        let body = json!({"resources":{"repositories":{"self":{"refName":format!("refs/heads/{}",self.job.branch),"version":self.job.commit}}},"variables":variables});
        self.run(self.client.post(self.runs()).json(&body), None)
            .await
    }

    async fn find(&self, _: Uuid) -> std::result::Result<Option<Observed>, ProviderError> {
        Ok(None)
    }

    async fn read(&self, _: Uuid, id: &BuildId) -> std::result::Result<Observed, ProviderError> {
        let BuildId::Number(number) = id else {
            return Err(ProviderError::Rejected);
        };
        self.run(
            self.client.get(format!("{}/{number}", self.runs())),
            Some(*number),
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn queues_pinned_yaml_and_checks_the_source_and_run_number() {
        let dispatch = Uuid::now_v7();
        let resources =
            json!({"repositories":{"self":{"refName":"refs/heads/main","version":"a".repeat(40)}}});
        let started =
            json!({"id":10,"pipeline":{"id":5},"resources":resources,"state":"inProgress"});
        let done = json!({"id":10,"pipeline":{"id":5},"resources":resources,"state":"completed","result":"failed"});
        let api = Router::new()
            .route(
                "/_apis/pipelines/5/runs",
                axum::routing::post(
                    move |headers: HeaderMap,
                          axum::extract::Query(query): axum::extract::Query<
                        BTreeMap<String, String>,
                    >,
                          Json(body): Json<Value>| async move {
                        assert!(
                            headers["authorization"]
                                .to_str()
                                .unwrap()
                                .starts_with("Basic ")
                        );
                        assert_eq!(query["api-version"], "7.1");
                        assert_eq!(body["resources"], resources);
                        assert_eq!(body["variables"]["CRAB_DISPATCH"]["value"], json!(dispatch));
                        assert_eq!(body["variables"]["CRAB_HEAD_SHA"]["value"], "head");
                        Json(started)
                    },
                ),
            )
            .route(
                "/_apis/pipelines/5/runs/{id}",
                get(move || async move { Json(done) }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut adapter = Azure::new(
            Job {
                organization: "org".into(),
                project: "project".into(),
                pipeline_id: 5,
                branch: "main".into(),
                commit: "a".repeat(40),
            },
            "fixture".into(),
        )
        .unwrap();
        adapter.project = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, api).await.unwrap() });
        let request = Request {
            dispatch,
            message: String::new(),
            env: BTreeMap::from([("CRAB_HEAD_SHA", "head".into())]),
        };
        let run = adapter.start(&request).await.ok().unwrap();
        assert_eq!(run.status, CheckStatus::InProgress);
        assert_eq!(
            adapter
                .read(dispatch, &run.id)
                .await
                .ok()
                .unwrap()
                .conclusion,
            Some(CheckConclusion::Failure)
        );
        assert!(matches!(
            adapter.read(dispatch, &BuildId::Number(11)).await,
            Err(ProviderError::Rejected)
        ));
        adapter.job.commit = "b".repeat(40);
        assert!(matches!(
            adapter.read(dispatch, &run.id).await,
            Err(ProviderError::Rejected)
        ));
        task.abort();
    }
}
