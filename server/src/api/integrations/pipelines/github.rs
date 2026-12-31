use jsonwebtoken::{Algorithm, EncodingKey, Header};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::{io::AsyncReadExt, sync::Mutex};
use url::Url;

use super::*;

pub(super) const API_VERSION: &str = "2026-03-10";
const MAX_KEY: usize = 16 * 1024;
// Installation tokens last an hour. Renew early so no request starts with a
// token that is about to lapse.
const TOKEN_RENEW_MS: u64 = 50 * 60 * 1000;

/// GitHub Actions adapter for one operator-pinned workflow, which Crab
/// dispatches with the operator's GitHub App.
pub(super) struct GitHubActions {
    config: crate::config::GitHubActionsJob,
    key: EncodingKey,
    http: reqwest::Client,
    api: Url,
    actor: tokio::sync::OnceCell<String>,
    token: Mutex<Option<(String, u64)>>,
}

#[derive(Serialize)]
struct Claims {
    iss: String,
    iat: u64,
    exp: u64,
}

#[derive(Deserialize)]
struct Token {
    token: String,
}

#[derive(Deserialize)]
struct App {
    id: u64,
    slug: String,
}

#[derive(Deserialize)]
struct Dispatched {
    workflow_run_id: u64,
}

#[derive(Deserialize)]
struct Runs {
    workflow_runs: Vec<Run>,
}

#[derive(Deserialize)]
struct Run {
    id: u64,
    workflow_id: u64,
    display_title: String,
    event: String,
    head_branch: Option<String>,
    head_sha: String,
    status: Option<String>,
    conclusion: Option<String>,
    actor: Actor,
    repository: RunRepository,
}

#[derive(Deserialize)]
struct Actor {
    login: String,
}

#[derive(Deserialize)]
struct RunRepository {
    id: u64,
}

pub(super) fn jwt(id: u64, key: &EncodingKey) -> std::result::Result<String, ProviderError> {
    let now = now_ms()? / 1000;
    jsonwebtoken::encode(
        &Header::new(Algorithm::RS256),
        &Claims {
            iss: id.to_string(),
            iat: now.saturating_sub(60),
            exp: now.saturating_add(480),
        },
        key,
    )
    .map_err(|_| ProviderError::Rejected)
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Installation {
    pub app_id: u64,
    pub installation: u64,
    pub repository_id: u64,
}

impl Installation {
    pub(super) fn valid(&self, pem: &str) -> bool {
        [self.app_id, self.installation, self.repository_id]
            .into_iter()
            .all(|id| app::number(id).is_ok())
            && pem.len() <= MAX_KEY
            && EncodingKey::from_rsa_pem(pem.as_bytes()).is_ok()
    }

    pub(super) async fn checks_token(
        &self,
        client: &reqwest::Client,
        pem: &str,
    ) -> std::result::Result<String, ProviderError> {
        let key = EncodingKey::from_rsa_pem(pem.as_bytes()).map_err(|_| ProviderError::Rejected)?;
        let request = api_request(
            client,
            reqwest::Method::POST,
            &format!("app/installations/{}/access_tokens", self.installation),
        )
        .bearer_auth(jwt(self.app_id, &key)?)
        .json(&json!({"repository_ids":[self.repository_id], "permissions":{"checks":"read"}}));
        let token: Token = http::send(request).await?;
        Ok(token.token)
    }
}

pub(super) fn api_request(
    client: &reqwest::Client,
    method: reqwest::Method,
    path: &str,
) -> reqwest::RequestBuilder {
    let request = client
        .request(method, format!("https://api.github.com/{path}"))
        .header("X-GitHub-Api-Version", API_VERSION)
        .header("Accept", "application/vnd.github+json");
    #[cfg(test)]
    let request = deployments::route(request);
    request
}

impl GitHubActions {
    pub(super) async fn load(config: &crate::GitHubActionsBinding) -> crate::Result<Self> {
        let unreadable = || crate::Error::Config("GitHub App key file could not be read");
        let mut pem = Vec::new();
        tokio::fs::File::open(&config.private_key_file)
            .await
            .map_err(|_| unreadable())?
            .take(MAX_KEY as u64 + 1)
            .read_to_end(&mut pem)
            .await
            .map_err(|_| unreadable())?;
        if pem.len() > MAX_KEY {
            return Err(crate::Error::Config(
                "GitHub App key file exceeds its size limit",
            ));
        }
        Self::from_pem(&config.settings, &pem)
    }

    pub(super) fn from_pem(
        config: &crate::config::GitHubActionsJob,
        pem: &[u8],
    ) -> crate::Result<Self> {
        let key = EncodingKey::from_rsa_pem(pem)
            .map_err(|_| crate::Error::Config("GitHub App key file contains an invalid key"))?;
        let api = Url::parse("https://api.github.com/")
            .map_err(|_| crate::Error::Config("GitHub API address is invalid"))?;
        Self::new(config.clone(), key, api)
    }

    fn new(
        config: crate::config::GitHubActionsJob,
        key: EncodingKey,
        api: Url,
    ) -> crate::Result<Self> {
        Ok(Self {
            config,
            key,
            http: http::client()?,
            api,
            actor: tokio::sync::OnceCell::new(),
            token: Mutex::new(None),
        })
    }

    fn request(
        &self,
        method: reqwest::Method,
        path: &str,
        token: &str,
    ) -> std::result::Result<reqwest::RequestBuilder, ProviderError> {
        let url = self.api.join(path).map_err(|_| ProviderError::Rejected)?;
        Ok(self
            .http
            .request(method, url)
            .bearer_auth(token)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", API_VERSION))
    }

    /// The App's bot login, which dispatched every run Crab may adopt.
    async fn actor(&self) -> std::result::Result<&str, ProviderError> {
        self.actor
            .get_or_try_init(|| async {
                let app: App = http::send(self.request(
                    reqwest::Method::GET,
                    "app",
                    &jwt(self.config.app_id, &self.key)?,
                )?)
                .await?;
                if app.id != self.config.app_id
                    || app.slug.is_empty()
                    || !app
                        .slug
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
                {
                    return Err(ProviderError::Rejected);
                }
                Ok(format!("{}[bot]", app.slug))
            })
            .await
            .map(String::as_str)
    }

    /// An installation token that can act only on the workflow's repository.
    async fn token(&self) -> std::result::Result<String, ProviderError> {
        let now = now_ms()?;
        let mut cached = self.token.lock().await;
        if let Some((token, minted)) = cached.as_ref()
            && now.saturating_sub(*minted) < TOKEN_RENEW_MS
        {
            return Ok(token.clone());
        }
        let path = format!(
            "app/installations/{}/access_tokens",
            self.config.installation
        );
        let minted: Token = http::send(
            self.request(
                reqwest::Method::POST,
                &path,
                &jwt(self.config.app_id, &self.key)?,
            )?
            .json(&json!({
                "repository_ids": [self.config.repository_id],
                "permissions": {"actions": "write"},
            })),
        )
        .await?;
        *cached = Some((minted.token.clone(), now));
        Ok(minted.token)
    }

    async fn api<T: DeserializeOwned>(
        &self,
        method: reqwest::Method,
        path: &str,
        build: impl FnOnce(reqwest::RequestBuilder) -> reqwest::RequestBuilder,
    ) -> std::result::Result<T, ProviderError> {
        let token = self.token().await?;
        let path = format!("repos/{}/{path}", self.config.repository);
        let response = build(self.request(method, &path, &token)?)
            .send()
            .await
            .map_err(|_| ProviderError::Unconfirmed)?;
        if response.status() == reqwest::StatusCode::UNAUTHORIZED {
            // An installation token can lapse or be revoked before renewal.
            *self.token.lock().await = None;
            return Err(ProviderError::Unconfirmed);
        }
        http::json(response).await
    }

    pub(super) async fn workflows(&self) -> Result<Vec<managed::Resource>> {
        #[derive(Deserialize)]
        struct Page {
            workflows: Vec<managed::Resource>,
        }
        let page: Page = self.api(reqwest::Method::GET, "actions/workflows", |r| {
            r.query(&[("per_page","50")])
        }).await.map_err(|_| {
            Error::Invalid("Could not list workflows. Check the GitHub App installation and repository access.")
        })?;
        Ok(page.workflows)
    }

    fn url(&self, run: u64) -> String {
        format!(
            "https://github.com/{}/actions/runs/{run}",
            self.config.repository
        )
    }

    /// Accepts only App-dispatched runs of the pinned workflow commit that
    /// carry this dispatch in their title.
    async fn verify(
        &self,
        run: Run,
        dispatch: Uuid,
    ) -> std::result::Result<Observed, ProviderError> {
        let actor = self.actor().await?;
        if run.workflow_id != self.config.workflow
            || run.repository.id != self.config.repository_id
            || run.event != "workflow_dispatch"
            || run.head_branch.as_deref() != Some(self.config.branch.as_str())
            || run.head_sha != self.config.commit
            || run.display_title != title(dispatch)
            || !run.actor.login.eq_ignore_ascii_case(actor)
            || app::number(run.id).is_err()
        {
            return Err(ProviderError::Rejected);
        }
        let (status, conclusion) = state(run.status.as_deref(), run.conclusion.as_deref());
        Ok(Observed {
            id: BuildId::Number(run.id),
            url: Some(self.url(run.id)),
            status,
            conclusion,
        })
    }
}

#[async_trait::async_trait]
impl Adapter for GitHubActions {
    fn provider(&self) -> Provider {
        Provider::GithubActions
    }

    fn label(&self) -> String {
        format!(
            "{} · workflow {}",
            self.config.repository, self.config.workflow
        )
    }

    fn revision(&self) -> [u8; 32] {
        let mut fingerprint = blake3::Hasher::new();
        for value in [
            self.config.app_id,
            self.config.installation,
            self.config.repository_id,
            self.config.workflow,
        ] {
            fingerprint.update(&value.to_le_bytes());
        }
        for value in [
            &self.config.repository,
            &self.config.branch,
            &self.config.commit,
        ] {
            fingerprint.update(value.as_bytes());
            fingerprint.update(b"\0");
        }
        *fingerprint.finalize().as_bytes()
    }

    async fn start(&self, request: &Request) -> std::result::Result<Observed, ProviderError> {
        let path = format!("actions/workflows/{}/dispatches", self.config.workflow);
        let dispatched: Dispatched = self
            .api(reqwest::Method::POST, &path, |builder| {
                builder.json(&json!({"ref": self.config.branch, "inputs": request.inputs()}))
            })
            .await?;
        // The reply names only the run. Every read verifies its dispatch.
        let number =
            app::number(dispatched.workflow_run_id).map_err(|_| ProviderError::Unconfirmed)?;
        Ok(Observed {
            id: BuildId::Number(number),
            url: Some(self.url(number)),
            status: CheckStatus::Queued,
            conclusion: None,
        })
    }

    async fn find(&self, dispatch: Uuid) -> std::result::Result<Option<Observed>, ProviderError> {
        let actor = self.actor().await?;
        let path = format!("actions/workflows/{}/runs", self.config.workflow);
        let runs: Runs = self
            .api(reqwest::Method::GET, &path, |builder| {
                builder.query(&[
                    ("event", "workflow_dispatch"),
                    ("branch", self.config.branch.as_str()),
                    ("actor", actor),
                    ("per_page", "100"),
                ])
            })
            .await?;
        let title = title(dispatch);
        let mut matches: Vec<_> = runs
            .workflow_runs
            .into_iter()
            .filter(|run| run.display_title == title)
            .collect();
        if matches.len() > 1 {
            return Err(ProviderError::Rejected);
        }
        match matches.pop() {
            Some(run) => self.verify(run, dispatch).await.map(Some),
            None => Ok(None),
        }
    }

    async fn read(
        &self,
        dispatch: Uuid,
        id: &BuildId,
    ) -> std::result::Result<Observed, ProviderError> {
        let BuildId::Number(number) = id else {
            return Err(ProviderError::Rejected);
        };
        let path = format!("actions/runs/{number}");
        let run: Run = self
            .api(reqwest::Method::GET, &path, |builder| builder)
            .await?;
        let observed = self.verify(run, dispatch).await?;
        if &observed.id != id {
            return Err(ProviderError::Rejected);
        }
        Ok(observed)
    }
}

/// The run name the workflow sets from its `crab_dispatch` input.
fn title(dispatch: Uuid) -> String {
    format!("Crab {dispatch}")
}

fn now_ms() -> std::result::Result<u64, ProviderError> {
    let millis = crate::cells::unix_now_ms().map_err(|_| ProviderError::Unconfirmed)?;
    u64::try_from(millis).map_err(|_| ProviderError::Unconfirmed)
}

pub(super) fn state(
    status: Option<&str>,
    conclusion: Option<&str>,
) -> (CheckStatus, Option<CheckConclusion>) {
    use CheckConclusion::*;
    use CheckStatus::*;
    match status {
        Some("queued" | "requested" | "waiting" | "pending") => (Queued, None),
        Some("in_progress") => (InProgress, None),
        Some("completed") => (
            Completed,
            Some(match conclusion {
                Some("success") => Success,
                Some("neutral") => Neutral,
                Some("skipped") => Skipped,
                Some("cancelled") => Cancelled,
                Some("timed_out") => TimedOut,
                Some("action_required") => ActionRequired,
                // Unknown terminal outcomes never satisfy a protected branch.
                _ => Failure,
            }),
        ),
        _ => (Completed, Some(ActionRequired)),
    }
}

#[cfg(test)]
#[path = "github_tests.rs"]
mod tests;
