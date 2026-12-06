use std::time::Duration;

use serde::Deserialize;

use super::*;

/// Buildkite REST adapter for one operator-pinned pipeline.
pub(super) struct Buildkite {
    config: crate::BuildkiteBinding,
    client: reqwest::Client,
    token: String,
    builds: String,
}

impl Buildkite {
    pub(super) async fn load(config: &crate::BuildkiteBinding) -> crate::Result<Self> {
        let token = tokio::fs::read_to_string(&config.token_file)
            .await
            .map_err(|_| crate::Error::Config("Buildkite token file could not be read"))?;
        let token = token.trim();
        if token.is_empty()
            || token.len() > 1024
            || !token.bytes().all(|byte| byte.is_ascii_graphic())
        {
            return Err(crate::Error::Config(
                "Buildkite token file contains an invalid token",
            ));
        }
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|_| crate::Error::Config("Buildkite HTTP client could not be configured"))?;
        Ok(Self {
            builds: format!(
                "https://api.buildkite.com/v2/organizations/{}/pipelines/{}/builds",
                config.organization, config.pipeline
            ),
            config: config.clone(),
            client,
            token: token.into(),
        })
    }

    #[cfg(test)]
    pub(super) fn fixture(config: crate::BuildkiteBinding, builds: String) -> Self {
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
        let mut response = request
            .bearer_auth(&self.token)
            .send()
            .await
            .map_err(|_| ProviderError::Unconfirmed)?;
        let status = response.status();
        if !status.is_success() {
            return Err(
                if status.is_client_error() && !matches!(status.as_u16(), 408 | 429) {
                    ProviderError::Rejected
                } else {
                    ProviderError::Unconfirmed
                },
            );
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| ProviderError::Unconfirmed)?
        {
            if bytes.len().saturating_add(chunk.len()) > 2 * 1024 * 1024 {
                return Err(ProviderError::Unconfirmed);
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&bytes).map_err(|_| ProviderError::Unconfirmed)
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
        let (status, conclusion) = state(&build.state);
        Ok(Observed {
            number: build.number,
            status,
            conclusion,
            tested: build
                .meta_data
                .get(TESTED_SHA_KEY)
                .and_then(Value::as_str)
                .map(str::to_owned),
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

    fn url(&self, build: u64) -> String {
        format!("https://buildkite.com/{}/builds/{build}", self.label())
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
        number: u64,
    ) -> std::result::Result<Observed, ProviderError> {
        let build: Build = self
            .api(
                self.client
                    .get(format!("{}/{number}", self.builds))
                    .query(&[("exclude_jobs", "true")]),
            )
            .await?;
        let observed = self.verify(build, dispatch)?;
        if observed.number != number {
            return Err(ProviderError::Rejected);
        }
        Ok(observed)
    }
}

const DISPATCH_KEY: &str = "crab-dispatch";
const TESTED_SHA_KEY: &str = "crab-tested-sha";

#[derive(Deserialize)]
struct Build {
    number: u64,
    commit: String,
    branch: String,
    source: String,
    state: String,
    pipeline: Pipeline,
    meta_data: serde_json::Map<String, Value>,
}

#[derive(Deserialize)]
struct Pipeline {
    id: Uuid,
}

fn state(value: &str) -> (CheckStatus, Option<CheckConclusion>) {
    use CheckConclusion::*;
    use CheckStatus::*;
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
            state("passed"),
            (CheckStatus::Completed, Some(CheckConclusion::Success))
        );
        assert_eq!(
            state("skipped"),
            (CheckStatus::Completed, Some(CheckConclusion::Skipped))
        );
        assert_eq!(state("blocked"), (CheckStatus::InProgress, None));
    }
}
