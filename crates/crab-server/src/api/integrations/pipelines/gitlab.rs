use super::*;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Job {
    pub(super) project_id: u64,
    pub(super) branch: String,
    pub(super) commit: String,
}

pub(super) struct GitLab {
    client: reqwest::Client,
    project: String,
    token: String,
    job: Job,
}

async fn list<T: serde::de::DeserializeOwned>(
    token: &str,
    path: &str,
    query: &[(&str, &str)],
    message: &'static str,
) -> Result<Vec<T>> {
    let client = http::client().map_err(|_| Error::CellContract("GitLab client unavailable"))?;
    let request = client
        .get(format!("https://gitlab.com/api/v4/projects{path}"))
        .header("PRIVATE-TOKEN", token)
        .query(query)
        .query(&[("per_page", "50")]);
    #[cfg(test)]
    let request = deployments::tests::route(request);
    let mut rows: Vec<T> = http::send(request)
        .await
        .map_err(|_| Error::Invalid(message))?;
    rows.truncate(50);
    Ok(rows)
}

pub(super) async fn resources(token: &str) -> Result<Vec<managed::Resource>> {
    #[derive(Deserialize)]
    struct Project {
        id: u64,
        path_with_namespace: String,
    }
    let projects: Vec<Project> = list(
        token,
        "",
        &[("membership", "true"), ("simple", "true")],
        "Could not list GitLab projects. Check the token and API access.",
    )
    .await?;
    Ok(projects
        .into_iter()
        .filter(|project| {
            app::number(project.id).is_ok()
                && !project.path_with_namespace.is_empty()
                && project.path_with_namespace.len() <= 512
                && !project.path_with_namespace.chars().any(char::is_control)
        })
        .map(|project| managed::Resource {
            id: project.id,
            name: project.path_with_namespace,
        })
        .collect())
}

pub(super) async fn branches(
    project_id: u64,
    token: &str,
    protected_only: bool,
) -> Result<Vec<Job>> {
    #[derive(Deserialize)]
    struct Branch {
        name: String,
        protected: bool,
        commit: Commit,
    }
    let path = format!("/{project_id}/repository/branches");
    let branches: Vec<Branch> = list(
        token,
        &path,
        &[],
        "Could not list GitLab branches. Check repository access.",
    )
    .await?;
    Ok(branches
        .into_iter()
        .filter(|row| {
            (!protected_only || row.protected) && crate::config::pinned(&row.name, &row.commit.id)
        })
        .map(|row| Job {
            project_id,
            branch: row.name,
            commit: row.commit.id,
        })
        .collect())
}

#[derive(Deserialize)]
struct Commit {
    id: String,
}

impl GitLab {
    pub(super) fn new(job: Job, token: String) -> Result<Self> {
        if app::number(job.project_id).is_err()
            || !crate::config::pinned(&job.branch, &job.commit)
            || !http::valid_token(&token)
        {
            return Err(Error::Invalid(
                "Invalid GitLab project, control revision or API token",
            ));
        }
        Ok(Self {
            client: http::client().map_err(|_| Error::CellContract("GitLab client unavailable"))?,
            project: format!("https://gitlab.com/api/v4/projects/{}", job.project_id),
            job,
            token,
        })
    }

    async fn api<T: serde::de::DeserializeOwned>(
        &self,
        request: reqwest::RequestBuilder,
    ) -> std::result::Result<T, ProviderError> {
        http::send(request.header("PRIVATE-TOKEN", &self.token)).await
    }

    fn verify(&self, run: Pipeline) -> std::result::Result<Observed, ProviderError> {
        if run.project_id != self.job.project_id
            || run.sha != self.job.commit
            || run.r#ref != self.job.branch
            || run.source != "api"
            || app::number(run.id).is_err()
            || !run.web_url.starts_with("https://gitlab.com/")
            || statuses::validate_target(Some(&run.web_url)).is_err()
        {
            return Err(ProviderError::Rejected);
        }
        let (status, conclusion) = state(&run.status);
        Ok(Observed {
            id: BuildId::Number(run.id),
            url: Some(run.web_url),
            status,
            conclusion,
        })
    }
}

pub(super) fn state(status: &str) -> (CheckStatus, Option<CheckConclusion>) {
    use CheckConclusion::*;
    use CheckStatus::*;
    match status {
        "created" | "waiting_for_resource" | "preparing" | "pending" | "scheduled" => {
            (Queued, None)
        }
        "running" | "manual" | "canceling" => (InProgress, None),
        "success" => (Completed, Some(Success)),
        "failed" => (Completed, Some(Failure)),
        "canceled" => (Completed, Some(Cancelled)),
        "skipped" => (Completed, Some(Skipped)),
        _ => (Completed, Some(ActionRequired)),
    }
}

#[derive(Deserialize)]
struct Pipeline {
    id: u64,
    project_id: u64,
    r#ref: String,
    sha: String,
    source: String,
    status: String,
    web_url: String,
}

#[async_trait::async_trait]
impl Adapter for GitLab {
    fn provider(&self) -> Provider {
        Provider::Gitlab
    }
    fn label(&self) -> String {
        format!("Project {} · {}", self.job.project_id, self.job.branch)
    }
    fn revision(&self) -> [u8; 32] {
        *blake3::hash(format!("{}\0{}", self.label(), self.job.commit).as_bytes()).as_bytes()
    }

    async fn start(&self, request: &Request) -> std::result::Result<Observed, ProviderError> {
        // GitLab queues by ref. Check it before dispatch and verify the actual
        // pipeline SHA again, since the protected branch can move in between.
        let mut url = reqwest::Url::parse(&format!("{}/repository/commits", self.project))
            .map_err(|_| ProviderError::Rejected)?;
        url.path_segments_mut()
            .map_err(|_| ProviderError::Rejected)?
            .push(&self.job.branch);
        let commit: Commit = self.api(self.client.get(url)).await?;
        if commit.id != self.job.commit {
            return Err(ProviderError::Rejected);
        }
        let variables: Vec<_> = request
            .variables()
            .map(|(key, value)| json!({"key":key,"value":value}))
            .collect();
        let run = self
            .api(
                self.client
                    .post(format!("{}/pipeline", self.project))
                    .json(&json!({"ref":self.job.branch,"variables":variables})),
            )
            .await?;
        self.verify(run)
    }

    async fn find(&self, _: Uuid) -> std::result::Result<Option<Observed>, ProviderError> {
        Ok(None)
    }

    async fn read(&self, _: Uuid, id: &BuildId) -> std::result::Result<Observed, ProviderError> {
        let BuildId::Number(number) = id else {
            return Err(ProviderError::Rejected);
        };
        let run: Pipeline = self
            .api(
                self.client
                    .get(format!("{}/pipelines/{number}", self.project)),
            )
            .await?;
        if run.id != *number {
            return Err(ProviderError::Rejected);
        }
        self.verify(run)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn starts_only_at_the_pinned_ref_and_follows_its_own_pipeline() {
        let sha = "a".repeat(40);
        let dispatch = Uuid::now_v7();
        let reply = |status: &str| json!({"id":7,"project_id":123,"ref":"ci/main","sha":sha,"source":"api","status":status,"web_url":"https://gitlab.com/org/ci/-/pipelines/7"});
        let created = reply("pending");
        let done = reply("success");
        let api=Router::new()
          .route("/repository/commits/{branch}", get(|Path(branch):Path<String>|async move{
            Json(json!({"id":if branch=="ci/main"{"a".repeat(40)}else{"b".repeat(40)}}))
          }))
          .route("/pipeline",axum::routing::post(move |headers:HeaderMap,Json(body):Json<Value>|async move{
            assert!(headers["private-token"]=="fixture");
            assert_eq!(body["ref"],"ci/main");
            assert_eq!(body["variables"],json!([{"key":"CRAB_HEAD_SHA","value":"head"},{"key":"CRAB_DISPATCH","value":dispatch}]));
            Json(created)
          }))
          .route("/pipelines/{id}",get(move ||async move{Json(done)}));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut adapter = GitLab::new(
            Job {
                project_id: 123,
                branch: "ci/main".into(),
                commit: sha,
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
        assert_eq!(run.status, CheckStatus::Queued);
        assert_eq!(
            adapter
                .read(dispatch, &run.id)
                .await
                .ok()
                .unwrap()
                .conclusion,
            Some(CheckConclusion::Success)
        );
        assert!(matches!(
            adapter.read(dispatch, &BuildId::Number(8)).await,
            Err(ProviderError::Rejected)
        ));
        adapter.job.branch = "moved".into();
        assert!(matches!(
            adapter.start(&request).await,
            Err(ProviderError::Rejected)
        ));
        task.abort();
    }
}
