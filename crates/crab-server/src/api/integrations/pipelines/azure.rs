use super::*;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Job {
    pub(super) organization: String,
    pub(super) project: String,
    pub(super) pipeline_id: u64,
    branch: String,
    commit: String,
}

pub(super) struct Azure {
    client: reqwest::Client,
    project: String,
    token: String,
    job: Job,
}

fn project_url(organization: &str, project: &str) -> Result<String> {
    let segment = |s: &str| {
        !s.is_empty()
            && s.len() <= 128
            && !matches!(s, "." | "..")
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    };
    if !segment(organization) || !segment(project) {
        return Err(Error::Invalid(
            "Enter an Azure DevOps organization and project slug or ID",
        ));
    }
    Ok(format!("https://dev.azure.com/{organization}/{project}"))
}

pub(super) async fn resources(
    organization: &str,
    project: &str,
    token: &str,
) -> Result<Vec<managed::Resource>> {
    #[derive(Deserialize)]
    struct Page {
        value: Vec<managed::Resource>,
    }
    let project = project_url(organization, project)?;
    let client = http::client().map_err(|_| Error::CellContract("Azure client unavailable"))?;
    let page: Page = http::send(
        client
            .get(format!("{project}/_apis/pipelines"))
            .basic_auth("", Some(token))
            .query(&[("api-version", "7.1"), ("$top", "50")]),
    )
    .await
    .map_err(|_| {
        Error::Invalid("Could not list Azure pipelines. Check the project and token access.")
    })?;
    Ok(page.value)
}

impl Azure {
    pub(super) fn new(job: Job, token: String) -> Result<Self> {
        let project = project_url(&job.organization, &job.project)?;
        if job.pipeline_id == 0
            || job.pipeline_id > i32::MAX as u64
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
