use super::*;

pub(super) struct External {
    client: reqwest::Client,
    runs: String,
    job: String,
    revision: String,
    label: String,
    token: String,
}

impl External {
    pub(super) async fn load(config: &crate::ExternalBinding) -> crate::Result<Self> {
        Ok(Self::new(
            &config.settings,
            http::token_file(&config.token_file).await?,
            http::client()?,
        ))
    }

    pub(super) fn new(
        config: &crate::config::ExternalJob,
        token: String,
        client: reqwest::Client,
    ) -> Self {
        Self {
            client,
            runs: format!("{}/v1/runs", config.endpoint.as_str().trim_end_matches('/')),
            job: config.job.clone(),
            revision: config.revision.clone(),
            label: config.label.clone(),
            token,
        }
    }

    fn verify(&self, run: Reply, dispatch: Uuid) -> std::result::Result<Observed, ProviderError> {
        let id = BuildId::Opaque(run.run_id);
        if run.dispatch_id != dispatch
            || run.job != self.job
            || run.revision != self.revision
            || !id.valid()
            || super::super::super::checks::validate_state(run.status, run.conclusion).is_err()
            || run
                .details_url
                .as_deref()
                .is_some_and(|url| url.chars().any(char::is_control))
            || statuses::validate_target(run.details_url.as_deref()).is_err()
        {
            return Err(ProviderError::Rejected);
        }
        Ok(Observed {
            id,
            url: run.details_url,
            status: run.status,
            conclusion: run.conclusion,
        })
    }
}

#[derive(Deserialize)]
struct Reply {
    dispatch_id: Uuid,
    job: String,
    revision: String,
    run_id: String,
    status: CheckStatus,
    conclusion: Option<CheckConclusion>,
    details_url: Option<String>,
}

#[async_trait::async_trait]
impl Adapter for External {
    fn provider(&self) -> Provider {
        Provider::External
    }

    fn label(&self) -> String {
        self.label.clone()
    }

    fn revision(&self) -> [u8; 32] {
        let mut fingerprint = blake3::Hasher::new();
        for value in [&self.runs, &self.job, &self.revision] {
            fingerprint.update(value.as_bytes());
            fingerprint.update(&[0]);
        }
        *fingerprint.finalize().as_bytes()
    }

    async fn start(&self, request: &Request) -> std::result::Result<Observed, ProviderError> {
        let reply = http::send(self.client.post(&self.runs).bearer_auth(&self.token).json(
            &json!({
                "dispatch_id": request.dispatch,
                "job": self.job,
                "revision": self.revision,
                "inputs": request.env,
            }),
        ))
        .await?;
        // The connector may already have created a run. Recover only by dispatch.
        self.verify(reply, request.dispatch)
            .map_err(|_| ProviderError::Unconfirmed)
    }

    async fn find(&self, dispatch: Uuid) -> std::result::Result<Option<Observed>, ProviderError> {
        let response = self
            .client
            .get(format!("{}/{dispatch}", self.runs))
            .bearer_auth(&self.token)
            .send()
            .await
            .map_err(|_| ProviderError::Unconfirmed)?;
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let reply = http::json(response).await?;
        self.verify(reply, dispatch).map(Some)
    }

    async fn read(
        &self,
        dispatch: Uuid,
        id: &BuildId,
    ) -> std::result::Result<Observed, ProviderError> {
        let run = self
            .find(dispatch)
            .await?
            .ok_or(ProviderError::Unconfirmed)?;
        if &run.id != id {
            return Err(ProviderError::Rejected);
        }
        Ok(run)
    }
}

#[cfg(test)]
#[path = "external_tests.rs"]
mod tests;
