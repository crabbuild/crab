use std::time::Duration;

use futures_util::{StreamExt, stream};
use serde::Deserialize;

use super::*;
use crate::cells::repository::{
    CheckOutputRecord, CheckReportInput, ListPulls, SearchInput, integrations::buildkite as cell,
};

mod transport;
pub(super) use transport::{credentials, machine_path, routes};

const INTERVAL: Duration = Duration::from_secs(5);
const DISPATCH_KEY: &str = "crab-dispatch";
const TESTED_SHA_KEY: &str = "crab-tested-sha";

#[derive(Default)]
pub(crate) struct Buildkite {
    bindings: Vec<Binding>,
}

struct Binding {
    config: crate::BuildkiteBinding,
    client: reqwest::Client,
    token: String,
    revision: [u8; 32],
    builds: String,
}

impl Buildkite {
    pub(crate) async fn load(bindings: &[crate::BuildkiteBinding]) -> crate::Result<Self> {
        let mut configured = Vec::with_capacity(bindings.len());
        for config in bindings {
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
                .map_err(|_| {
                    crate::Error::Config("Buildkite HTTP client could not be configured")
                })?;
            let mut fingerprint = blake3::Hasher::new();
            fingerprint.update(config.pipeline_id.as_bytes());
            for value in [
                &config.organization,
                &config.pipeline,
                &config.branch,
                &config.commit,
            ] {
                fingerprint.update(value.as_bytes());
                fingerprint.update(b"\0");
            }
            configured.push(Binding {
                config: config.clone(),
                client,
                token: token.into(),
                revision: *fingerprint.finalize().as_bytes(),
                builds: format!(
                    "https://api.buildkite.com/v2/organizations/{}/pipelines/{}/builds",
                    config.organization, config.pipeline
                ),
            });
        }
        Ok(Self {
            bindings: configured,
        })
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.bindings.is_empty()
    }

    pub(in crate::api) fn enabled(&self, repo: Uuid) -> Vec<(Uuid, [u8; 32])> {
        self.bindings
            .iter()
            .filter(|row| row.config.crab_repository == repo)
            .map(|row| (row.config.id, row.revision))
            .collect()
    }

    pub(super) fn revision(&self, repo: Uuid, binding: Uuid) -> Option<[u8; 32]> {
        self.binding(repo, binding).map(|row| row.revision)
    }

    fn installed(&self, repo: Uuid, installation: &cell::Installation) -> Option<&Binding> {
        self.binding(repo, installation.binding)
            .filter(|row| row.revision == installation.revision)
    }

    pub(super) fn options(&self, repo: Uuid) -> Vec<Value> {
        self.bindings
            .iter()
            .filter(|row| row.config.crab_repository == repo)
            .map(|row| json!({"id":row.config.id,"pipeline":row.label()}))
            .collect()
    }

    pub(super) fn label(&self, repo: Uuid, installation: &cell::Installation) -> Option<String> {
        self.installed(repo, installation).map(Binding::label)
    }

    fn binding(&self, repo: Uuid, id: Uuid) -> Option<&Binding> {
        self.bindings
            .iter()
            .find(|row| row.config.crab_repository == repo && row.config.id == id)
    }
}

impl Binding {
    fn label(&self) -> String {
        format!("{}/{}", self.config.organization, self.config.pipeline)
    }

    fn url(&self, number: u64) -> String {
        format!("https://buildkite.com/{}/builds/{number}", self.label())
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

    async fn build(
        &self,
        origin: &str,
        repo: Uuid,
        run: &cell::Run,
        review: bool,
    ) -> std::result::Result<Build, ProviderError> {
        let request = run.id.to_string();
        if let Some(number) = run.build {
            let build: Build = self
                .api(
                    self.client
                        .get(format!("{}/{number}", self.builds))
                        .query(&[("exclude_jobs", "true")]),
                )
                .await?;
            if !self.matches(&build, &request) || build.number != number {
                return Err(ProviderError::Rejected);
            }
            return Ok(build);
        }
        if run.attempts > 1 {
            let mut matches: Vec<Build> = self
                .api(self.client.get(&self.builds).query(&[
                    ("meta_data[crab-dispatch]", request.as_str()),
                    ("per_page", "2"),
                    ("exclude_jobs", "true"),
                ]))
                .await?;
            if matches.len() > 1 {
                return Err(ProviderError::Rejected);
            }
            if let Some(build) = matches.pop() {
                return if self.matches(&build, &request) {
                    Ok(build)
                } else {
                    Err(ProviderError::Rejected)
                };
            }
            // Buildkite documents metadata search, but no idempotent create.
            // An empty search after a lost reply does not prove no build exists.
            return Err(ProviderError::Unconfirmed);
        }
        let source = format!("{origin}/ci/buildkite/{repo}/{}", run.id);
        let build: Build = self.api(self.client.post(&self.builds).json(&json!({
            "commit": self.config.commit,
            "branch": self.config.branch,
            "message": format!("Crab PR #{} at {}", run.target.pull, run.target.oid),
            "meta_data": {(DISPATCH_KEY): request},
            "env": {
                "CRAB_HEAD_SHA":run.target.oid,
                "CRAB_BASE_SHA":run.target.base.as_deref().unwrap_or(""),
                "CRAB_HEAD_URL":format!("{source}/head.git"),
                "CRAB_BASE_URL":format!("{source}/base.git"),
                "CRAB_REVIEW_URL": if review && run.target.base.is_some() { format!("{source}/review") } else { String::new() },
            },
        }))).await?;
        if !self.matches(&build, &request) {
            return Err(ProviderError::Unconfirmed);
        }
        Ok(build)
    }

    fn matches(&self, build: &Build, request: &str) -> bool {
        build.pipeline.id == self.config.pipeline_id
            && build.commit == self.config.commit
            && build.branch == self.config.branch
            && build.source == "api"
            && (build.meta_data.get(DISPATCH_KEY).and_then(Value::as_str) == Some(request))
            && app::number(build.number).is_ok()
    }
}

#[derive(Clone, Copy)]
enum ProviderError {
    Rejected,
    Unconfirmed,
}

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

async fn advance(
    server: &Server,
    repo: &Repository,
    row: &stored::Connection,
    target: cell::Target,
) -> Result<()> {
    let Some(installation) = &row.buildkite else {
        return Ok(());
    };
    let Some(binding) = server.buildkite.installed(repo.id, installation) else {
        return Ok(());
    };
    let Some(auth) = &server.auth else {
        return Ok(());
    };
    let routed = app::repository_cell(server, repo)?;
    if !app::query_output(
        routed
            .client
            .query::<cell::Due>(
                routed.target,
                None,
                cell::TargetKey {
                    target: target.clone(),
                    credential: row.credential,
                },
            )
            .await,
    )? {
        return Ok(());
    }
    let Some(run) = app::command_output(
        routed
            .client
            .command::<cell::Claim>(
                routed.target,
                app::mutation_identity()?,
                cell::ClaimInput {
                    target,
                    credential: row.credential,
                    request: Uuid::now_v7(),
                },
            )
            .await,
    )?
    else {
        return Ok(());
    };
    let now = u64::try_from(crate::cells::unix_now_ms().map_err(Error::Cell)?)
        .map_err(|_| Error::CellContract("Cell clock is negative"))?;
    let (build, status, conclusion, summary) = if now.saturating_sub(run.created_at) >= cell::RUN_MS
    {
        (
            run.build,
            CheckStatus::Completed,
            Some(CheckConclusion::TimedOut),
            "Buildkite did not finish before the Crab run expired.",
        )
    } else {
        match binding
            .build(&auth.origin(), repo.id, &run, installation.review)
            .await
        {
            Ok(build) => {
                let (status, conclusion) = state(&build.state);
                if conclusion == Some(CheckConclusion::Success)
                    && build.meta_data.get(TESTED_SHA_KEY).and_then(Value::as_str)
                        != Some(run.target.oid.as_str())
                {
                    (
                        Some(build.number),
                        CheckStatus::Completed,
                        Some(CheckConclusion::ActionRequired),
                        "Buildkite passed without confirming the exact Crab checkout.",
                    )
                } else {
                    (
                        Some(build.number),
                        status,
                        conclusion,
                        "Buildkite result for the exact Crab checkout.",
                    )
                }
            }
            Err(ProviderError::Rejected) => (
                run.build,
                CheckStatus::Completed,
                Some(CheckConclusion::ActionRequired),
                "Buildkite rejected the request or returned a run outside this connection.",
            ),
            Err(ProviderError::Unconfirmed) if run.build.is_none() && run.attempts >= 6 => (
                None,
                CheckStatus::Completed,
                Some(CheckConclusion::ActionRequired),
                "Buildkite dispatch could not be confirmed. Check the pipeline for this dispatch ID.",
            ),
            Err(ProviderError::Unconfirmed) => (
                run.build,
                CheckStatus::Queued,
                None,
                "Waiting for confirmation from Buildkite.",
            ),
        }
    };
    let details_url = build.map(|number| binding.url(number));
    app::command_output(
        routed
            .client
            .command::<cell::Save>(
                routed.target,
                app::mutation_identity()?,
                cell::SaveInput {
                    id: run.id,
                    lease: run.action_at,
                    build,
                    report: CheckReportInput {
                        status: super::super::checks::status_code(status),
                        conclusion: conclusion.map(super::super::checks::conclusion_code),
                        details_url,
                        output: CheckOutputRecord {
                            title: format!("Buildkite · {}", row.name),
                            summary: format!("{summary}\n\nDispatch: `{}`", run.id),
                            text: None,
                            steps: vec![],
                            annotations: vec![],
                        },
                    },
                },
            )
            .await,
    )?;
    Ok(())
}

pub(in crate::api) async fn candidate(
    server: &Server,
    repo: &Repository,
    pull: u64,
    oid: &str,
    required: &[Uuid],
) -> Result<()> {
    if server.buildkite.enabled(repo.id).is_empty() {
        return Ok(());
    }
    for row in connections(server, repo)
        .await?
        .into_iter()
        .filter(|row| required.contains(&row.id))
    {
        advance(
            server,
            repo,
            &row,
            cell::Target {
                connection: row.id,
                pull,
                oid: oid.into(),
                base: None,
            },
        )
        .await?;
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RetryRequest {
    request_id: Uuid,
}

pub(super) async fn retry(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, connection, previous)): Path<(String, String, Uuid, Uuid)>,
    Json(input): Json<RetryRequest>,
) -> Result<Json<Value>> {
    let repo = admin(&server, &principal, &(owner, name))?;
    if !app::membership(&server, &principal, &repo)
        .await?
        .principal
        .can_admin(repo.id)
    {
        return Err(Error::NotFound);
    }
    let routed = app::repository_cell(&server, &repo)?;
    let get = async |id| {
        app::query_output(
            routed
                .client
                .query::<cell::Get>(routed.target, None, id)
                .await,
        )
    };
    if let Some((_, row)) = get(input.request_id).await?
        && row.id == connection
    {
        return Ok(Json(json!({"queued":true})));
    }
    let (run, row) = get(previous).await?.ok_or(Error::NotFound)?;
    let installation = row.buildkite.as_ref().ok_or(Error::NotFound)?;
    if row.id != connection || server.buildkite.installed(repo.id, installation).is_none() {
        return Err(Error::NotFound);
    }
    let Some(live) = transport::live_head(&server, &repo, run.target.pull).await? else {
        return Err(Error::Conflict);
    };
    if live.head != run.target.oid || Some(&live.base) != run.target.base.as_ref() {
        return Err(Error::Conflict);
    }
    let retried = app::command_output(
        routed
            .client
            .command::<cell::Retry>(
                routed.target,
                app::mutation_identity()?,
                cell::RetryInput {
                    connection,
                    previous,
                    request: input.request_id,
                },
            )
            .await,
    )?;
    if !retried {
        return Err(Error::Conflict);
    }
    Ok(Json(json!({"queued":true})))
}

async fn sweep(
    server: &Server,
    repo: &Repository,
    before: Option<String>,
) -> Result<Option<String>> {
    let rows = connections(server, repo).await?;
    let enabled = server.buildkite.enabled(repo.id);
    let rows: Vec<_> = rows
        .iter()
        .filter(|row| {
            row.buildkite
                .as_ref()
                .is_some_and(|binding| enabled.contains(&(binding.binding, binding.revision)))
        })
        .collect();
    if rows.is_empty() {
        return Ok(None);
    }
    let routed = app::repository_cell(server, repo)?;
    let page = app::query_output(
        routed
            .client
            .query::<ListPulls>(
                routed.target,
                None,
                SearchInput {
                    before,
                    query: Some("is:open".into()),
                    limit: 20,
                    ..Default::default()
                },
            )
            .await,
    )?;
    stream::iter(page.items).for_each_concurrent(4, |item| {
        let rows = &rows;
        async move {
            let result: Result<()> = async {
                let Some(live) = transport::live_head(server, repo, item.number).await? else {
                    return Ok(());
                };
                for row in rows {
                    advance(server, repo, row, cell::Target {
                        connection: row.id, pull: item.number, oid: live.head.clone(), base: Some(live.base.clone()),
                    }).await?;
                }
                Ok(())
            }.await;
            if let Err(error) = result {
                tracing::warn!(repository = %repo.id, pull = item.number, %error, "Buildkite run reconciliation deferred");
            }
        }
    }).await;
    Ok(page.next)
}

pub(crate) async fn run(server: Arc<Server>) -> crate::Result<()> {
    let mut cursors = std::collections::BTreeMap::new();
    let mut interval = tokio::time::interval(INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            () = server.cancellation.cancelled() => return Ok(()),
            _ = interval.tick() => {}
        }
        let repositories: std::collections::BTreeSet<_> = server
            .buildkite
            .bindings
            .iter()
            .map(|row| row.config.crab_repository)
            .collect();
        for id in repositories {
            let Some(repo) = server.repositories.by_id(id) else {
                continue;
            };
            let before = cursors.remove(&id);
            let result = tokio::select! {
                () = server.cancellation.cancelled() => return Ok(()),
                result = sweep(&server, &repo, before) => result,
            };
            match result {
                Ok(Some(next)) => {
                    cursors.insert(id, next);
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(repository = %id, %error, "Buildkite repository reconciliation deferred")
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
