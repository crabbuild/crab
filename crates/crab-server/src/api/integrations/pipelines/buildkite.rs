use serde::Deserialize;

use super::*;

/// Buildkite REST adapter for one operator-pinned pipeline.
pub(super) struct Buildkite {
    config: crate::config::BuildkiteJob,
    client: reqwest::Client,
    token: String,
    builds: String,
}

pub(super) async fn resources(organization: &str, token: &str) -> Result<Vec<Value>> {
    #[derive(Deserialize)]
    struct Pipeline {
        id: Uuid,
        name: String,
    }
    let client = http::client().map_err(|_| Error::CellContract("Buildkite client unavailable"))?;
    let url = format!("https://api.buildkite.com/v2/organizations/{organization}/pipelines");
    let request = client
        .get(url)
        .query(&[("per_page", "50")])
        .bearer_auth(token);
    let rows: Vec<Pipeline> = http::send(request).await.map_err(|_| {
        Error::Invalid(
            "Could not list Buildkite pipelines. Check organization and pipeline read access.",
        )
    })?;
    Ok(rows
        .into_iter()
        .take(50)
        .map(|r| json!({"id":r.id,"name":r.name}))
        .collect())
}

impl Buildkite {
    pub(super) async fn load(config: &crate::BuildkiteBinding) -> crate::Result<Self> {
        Self::new(
            &config.settings,
            http::token_file(&config.token_file).await?,
        )
    }

    pub(super) fn new(config: &crate::config::BuildkiteJob, token: String) -> crate::Result<Self> {
        Ok(Self {
            builds: format!(
                "https://api.buildkite.com/v2/organizations/{}/pipelines/{}/builds",
                config.organization, config.pipeline
            ),
            config: config.clone(),
            client: http::client()?,
            token,
        })
    }

    #[cfg(test)]
    pub(super) fn fixture(config: crate::config::BuildkiteJob, builds: String) -> Self {
        Self {
            config,
            client: reqwest::Client::new(),
            token: "fixture-only".into(),
            builds,
        }
    }

    async fn api<T: serde::de::DeserializeOwned>(
        &self,
        request: reqwest::RequestBuilder,
    ) -> std::result::Result<T, ProviderError> {
        http::send(request.bearer_auth(&self.token)).await
    }

    /// Accepts only API builds of the pinned control commit for this dispatch.
    fn verify(&self, build: Build, dispatch: Uuid) -> std::result::Result<Observed, ProviderError> {
        let dispatch = dispatch.to_string();
        if build.pipeline.id != self.config.pipeline_id
            || build.commit != self.config.commit
            || build.branch != self.config.branch
            || build.source != "api"
            || build.meta_data.get(DISPATCH_KEY).and_then(Value::as_str) != Some(&dispatch)
            || app::number(build.number).is_err()
        {
            return Err(ProviderError::Rejected);
        }
        let (status, conclusion) = state(&build.state, build.blocked);
        Ok(Observed {
            id: BuildId::Number(build.number),
            url: Some(format!(
                "https://buildkite.com/{}/builds/{}",
                self.label(),
                build.number
            )),
            status,
            conclusion,
        })
    }
}

#[async_trait::async_trait]
impl Adapter for Buildkite {
    fn provider(&self) -> Provider {
        Provider::Buildkite
    }

    fn label(&self) -> String {
        format!("{}/{}", self.config.organization, self.config.pipeline)
    }

    fn revision(&self) -> [u8; 32] {
        let mut fingerprint = blake3::Hasher::new();
        fingerprint.update(self.config.pipeline_id.as_bytes());
        for value in [
            &self.config.organization,
            &self.config.pipeline,
            &self.config.branch,
            &self.config.commit,
        ] {
            fingerprint.update(value.as_bytes());
            fingerprint.update(b"\0");
        }
        *fingerprint.finalize().as_bytes()
    }

    async fn start(&self, request: &Request) -> std::result::Result<Observed, ProviderError> {
        let build: Build = self
            .api(self.client.post(&self.builds).json(&json!({
                "commit": self.config.commit,
                "branch": self.config.branch,
                "message": request.message,
                "meta_data": {(DISPATCH_KEY): request.dispatch.to_string()},
                "env": request.env,
            })))
            .await?;
        // A created build outside this dispatch cannot be trusted, but another
        // build may exist for it. Leave recovery to the dispatch search.
        self.verify(build, request.dispatch)
            .map_err(|_| ProviderError::Unconfirmed)
    }

    async fn find(&self, dispatch: Uuid) -> std::result::Result<Option<Observed>, ProviderError> {
        let mut matches: Vec<Build> = self
            .api(self.client.get(&self.builds).query(&[
                ("meta_data[crab-dispatch]", dispatch.to_string().as_str()),
                ("per_page", "2"),
                ("exclude_jobs", "true"),
            ]))
            .await?;
        if matches.len() > 1 {
            return Err(ProviderError::Rejected);
        }
        matches
            .pop()
            .map(|build| self.verify(build, dispatch))
            .transpose()
    }

    async fn read(
        &self,
        dispatch: Uuid,
        id: &BuildId,
    ) -> std::result::Result<Observed, ProviderError> {
        let BuildId::Number(number) = id else {
            return Err(ProviderError::Rejected);
        };
        let build: Build = self
            .api(
                self.client
                    .get(format!("{}/{number}", self.builds))
                    .query(&[("exclude_jobs", "true")]),
            )
            .await?;
        let observed = self.verify(build, dispatch)?;
        if &observed.id != id {
            return Err(ProviderError::Rejected);
        }
        Ok(observed)
    }
}

const DISPATCH_KEY: &str = "crab-dispatch";

#[derive(Deserialize)]
struct Build {
    number: u64,
    commit: String,
    branch: String,
    source: String,
    state: String,
    blocked: bool,
    pipeline: Pipeline,
    meta_data: serde_json::Map<String, Value>,
}

#[derive(Deserialize)]
struct Pipeline {
    id: Uuid,
}

fn state(value: &str, blocked: bool) -> (CheckStatus, Option<CheckConclusion>) {
    use CheckConclusion::*;
    use CheckStatus::*;
    // The REST API can report the previous state (including passed) while a
    // block step still prevents the pipeline from finishing.
    if blocked {
        return (InProgress, None);
    }
    match value {
        "creating" | "scheduled" => (Queued, None),
        "running" | "failing" | "blocked" | "canceling" => (InProgress, None),
        "passed" => (Completed, Some(Success)),
        "failed" => (Completed, Some(Failure)),
        "canceled" => (Completed, Some(Cancelled)),
        "skipped" | "not_run" => (Completed, Some(Skipped)),
        _ => (Completed, Some(ActionRequired)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buildkite_skips_are_distinct_from_success() {
        assert_eq!(
            state("passed", false),
            (CheckStatus::Completed, Some(CheckConclusion::Success))
        );
        assert_eq!(
            state("skipped", false),
            (CheckStatus::Completed, Some(CheckConclusion::Skipped))
        );
        assert_eq!(state("blocked", true), (CheckStatus::InProgress, None));
    }
}
