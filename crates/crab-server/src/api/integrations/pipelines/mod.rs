use std::{collections::BTreeMap, time::Duration};

use futures_util::{StreamExt, stream};
use serde::Deserialize;

use super::*;
use crate::cells::repository::{
    CheckOutputRecord, CheckReportInput, CheckStepRecord, ListPulls, SearchInput,
    integrations::{Provider, pipelines as cell, policies},
};
use cell::BuildId;

mod azure;
mod buildkite;
mod deployments;
mod external;
mod github;
mod gitlab;
mod http;
pub(super) mod managed;
mod results;
mod sonar;
mod transport;
mod workflows;
pub(crate) use transport::machine_path;
pub(super) use transport::{credentials, routes};

const INTERVAL: Duration = Duration::from_secs(5);
// Claims without a confirmed build before the run needs an administrator.
const MAX_UNCONFIRMED: u8 = 6;

/// A CI service that runs operator-authorized pipelines for Crab.
///
/// Adapters accept only builds of the pinned pipeline that they started for
/// a dispatch. A build either records `Request::dispatch`, or its ID comes
/// from the adapter's own start reply and `find` recovers nothing.
#[allow(
    clippy::double_must_use,
    reason = "async_trait marks boxed futures must-use; Result is also must-use"
)]
#[async_trait::async_trait]
trait Adapter: Send + Sync {
    fn provider(&self) -> Provider;

    /// Operator-facing pipeline name.
    fn label(&self) -> String;

    /// Fingerprint of the settings that a connection was authorized for.
    fn revision(&self) -> [u8; 32];

    async fn start(&self, request: &Request) -> std::result::Result<Observed, ProviderError>;

    /// Finds the build started for a dispatch whose reply was lost.
    async fn find(&self, dispatch: Uuid) -> std::result::Result<Option<Observed>, ProviderError>;

    async fn read(
        &self,
        dispatch: Uuid,
        build: &BuildId,
    ) -> std::result::Result<Observed, ProviderError>;
}

/// The build Crab asks a provider to start.
struct Request {
    dispatch: Uuid,
    message: String,
    env: BTreeMap<&'static str, String>,
}

impl Request {
    fn variables(&self) -> impl Iterator<Item = (&'static str, String)> + '_ {
        self.env
            .iter()
            .map(|(&key, value)| (key, value.clone()))
            .chain(std::iter::once((
                "CRAB_DISPATCH",
                self.dispatch.to_string(),
            )))
    }

    /// The run contract as lower-case pipeline inputs, with the dispatch ID.
    fn inputs(&self) -> serde_json::Map<String, Value> {
        self.variables()
            .map(|(name, value)| (name.to_ascii_lowercase(), json!(value)))
            .collect()
    }
}

/// A provider build in Crab check terms.
struct Observed {
    /// The provider's ID for the build, which Crab passes back to `read`.
    id: BuildId,
    /// The build page. Providers that queue builds before numbering them
    /// link the queued build somewhere else than the started one.
    url: Option<String>,
    status: CheckStatus,
    conclusion: Option<CheckConclusion>,
}

#[derive(Clone, Copy)]
enum ProviderError {
    /// The provider refused the request or returned a build outside the dispatch.
    Rejected,
    /// The outcome is unknown and the request may be repeated.
    Unconfirmed,
}

/// Operator-authorized pipelines that repository administrators may connect.
#[derive(Default)]
pub(crate) struct Pipelines {
    bindings: Vec<Binding>,
}

struct Binding {
    id: Uuid,
    repository: Uuid,
    revision: [u8; 32],
    adapter: Box<dyn Adapter>,
}

impl Pipelines {
    pub(crate) async fn load(config: &[crate::PipelineBinding]) -> crate::Result<Self> {
        let mut bindings = Vec::with_capacity(config.len());
        for binding in config {
            let adapter: Box<dyn Adapter> = match binding {
                crate::PipelineBinding::Buildkite(config) => {
                    Box::new(buildkite::Buildkite::load(config).await?)
                }
                crate::PipelineBinding::GithubActions(config) => {
                    Box::new(github::GitHubActions::load(config).await?)
                }
                crate::PipelineBinding::External(config) => {
                    Box::new(external::External::load(config).await?)
                }
            };
            let (id, repository) = binding.scope();
            bindings.push(Binding {
                id,
                repository,
                revision: adapter.revision(),
                adapter,
            });
        }
        Ok(Self { bindings })
    }

    fn active(
        &self,
        repo: Uuid,
        row: &stored::Connection,
        shared: &[managed::organization::JobOption],
    ) -> bool {
        if row.organization.is_some() {
            return shared.iter().any(|job| job.matches(row));
        }
        row.managed_label.is_some() || self.binding(repo, &row.pipeline).is_some()
    }

    /// Bindings and revisions whose results count for required checks.
    pub(in crate::api) fn installed(&self, repo: Uuid) -> Vec<(Uuid, [u8; 32])> {
        self.repository(repo)
            .map(|binding| (binding.id, binding.revision))
            .collect()
    }

    /// Sets the revision of a pipeline an administrator connects.
    pub(super) fn authorize(&self, repo: Uuid, pipeline: &mut cell::Pipeline) -> bool {
        let Some(binding) = self.repository(repo).find(|binding| {
            binding.id == pipeline.binding && binding.adapter.provider() == pipeline.provider
        }) else {
            return false;
        };
        pipeline.revision = binding.revision;
        true
    }

    pub(super) fn options(&self, repo: Uuid) -> Vec<Value> {
        self.repository(repo)
            .map(|binding| {
                json!({"id":binding.id, "provider":binding.adapter.provider(), "label":binding.adapter.label()})
            })
            .collect()
    }

    pub(super) fn label(&self, repo: Uuid, pipeline: &cell::Pipeline) -> Option<String> {
        self.binding(repo, pipeline)
            .map(|binding| binding.adapter.label())
    }

    /// The binding a connection was authorized for, while it is unchanged.
    fn binding(&self, repo: Uuid, pipeline: &cell::Pipeline) -> Option<&Binding> {
        self.repository(repo).find(|binding| {
            binding.id == pipeline.binding
                && binding.revision == pipeline.revision
                && binding.adapter.provider() == pipeline.provider
        })
    }

    fn repository(&self, repo: Uuid) -> impl Iterator<Item = &Binding> {
        self.bindings
            .iter()
            .filter(move |binding| binding.repository == repo)
    }
}

/// The build a run asks for. Every provider passes the same run contract to
/// the trusted step, which checks out, confirms and reviews under the run URL.
fn request(origin: &str, repo: Uuid, run: &cell::Run, reviewer: Option<Reviewer>) -> Request {
    let review = match reviewer.filter(|_| run.target.base.is_some()) {
        Some(Reviewer::CodeRabbit) => "1",
        Some(value) => Provider::from(value).id(),
        None => "",
    };
    Request {
        dispatch: run.id,
        message: format!("Crab PR #{} at {}", run.target.pull, run.target.oid),
        env: BTreeMap::from([
            (
                "CRAB_RUN_URL",
                format!("{origin}{}{repo}/{}", transport::PREFIX, run.id),
            ),
            ("CRAB_HEAD_SHA", run.target.oid.clone()),
            ("CRAB_BASE_SHA", run.target.base.clone().unwrap_or_default()),
            ("CRAB_REVIEW", review.into()),
        ]),
    }
}

async fn observe(
    adapter: &dyn Adapter,
    run: &cell::Run,
    request: impl FnOnce() -> Request,
) -> std::result::Result<Observed, ProviderError> {
    if let Some(build) = &run.build {
        return adapter.read(run.id, build).await;
    }
    if run.attempts > 1 {
        // An empty search after a lost reply cannot prove that no build exists.
        // Lookup only, so providers without idempotent create cannot duplicate it.
        return adapter
            .find(run.id)
            .await?
            .ok_or(ProviderError::Unconfirmed);
    }
    adapter.start(&request()).await
}

#[derive(Debug, PartialEq)]
struct Outcome {
    build: Option<BuildId>,
    url: Option<String>,
    status: CheckStatus,
    conclusion: Option<CheckConclusion>,
    summary: String,
}

fn outcome(
    provider: Provider,
    run: &cell::Run,
    observed: std::result::Result<Observed, ProviderError>,
) -> Outcome {
    let name = provider.name();
    // Without a new reply, the check keeps linking the build it last saw.
    let saved = || run.details_url().map(str::to_owned);
    let blocked = |build, url, summary| Outcome {
        build,
        url,
        status: CheckStatus::Completed,
        conclusion: Some(CheckConclusion::ActionRequired),
        summary,
    };
    match observed {
        // Only the trusted pipeline step can confirm which commit it tested.
        Ok(build) if build.conclusion == Some(CheckConclusion::Success) && !run.confirmed => {
            blocked(
                Some(build.id),
                build.url,
                format!("{name} passed without confirming the exact Crab checkout."),
            )
        }
        Ok(build) => Outcome {
            build: Some(build.id),
            url: build.url,
            status: build.status,
            conclusion: build.conclusion,
            summary: format!("{name} result for the exact Crab checkout."),
        },
        Err(ProviderError::Rejected) => blocked(
            run.build.clone(),
            saved(),
            format!("{name} rejected the request or returned a run outside this connection."),
        ),
        Err(ProviderError::Unconfirmed)
            if run.build.is_none() && run.attempts >= MAX_UNCONFIRMED =>
        {
            blocked(
                None,
                None,
                format!(
                    "{name} dispatch could not be confirmed. Check the pipeline for this dispatch ID."
                ),
            )
        }
        Err(ProviderError::Unconfirmed) => Outcome {
            build: run.build.clone(),
            url: saved(),
            status: CheckStatus::Queued,
            conclusion: None,
            summary: format!("Waiting for confirmation from {name}."),
        },
    }
}

fn policy_steps(
    row: &stored::Connection,
    run: &cell::Run,
    outcome: &mut Outcome,
) -> Vec<CheckStepRecord> {
    if row.policies.is_empty() || outcome.status != CheckStatus::Completed {
        return vec![];
    }
    if !run.confirmed || !policies::complete(&row.policies, &run.results) {
        if outcome.conclusion == Some(CheckConclusion::Success) {
            outcome.conclusion = Some(CheckConclusion::ActionRequired);
        }
        outcome
            .summary
            .push_str(" Required policy results were not confirmed.");
        return vec![];
    }
    let mut steps = Vec::with_capacity(run.results.len());
    for result in &run.results {
        let conclusion = match result.state {
            policies::State::Success => CheckConclusion::Success,
            policies::State::Failure => CheckConclusion::Failure,
            policies::State::Error => CheckConclusion::ActionRequired,
            policies::State::Skipped => CheckConclusion::Skipped,
        };
        if let Some(policy) = policies::find(&result.provider) {
            steps.push(CheckStepRecord {
                name: policy.name.into(),
                status: super::super::checks::status_code(CheckStatus::Completed),
                conclusion: Some(super::super::checks::conclusion_code(conclusion)),
                log: None,
            });
        }
    }
    if run
        .results
        .iter()
        .any(|r| r.state != policies::State::Success)
    {
        if outcome.conclusion == Some(CheckConclusion::Success) {
            outcome.conclusion = Some(CheckConclusion::Failure);
        }
        outcome.summary.push_str(
            " Required policies did not all pass. See the results reported by the trusted CI job.",
        );
    } else {
        outcome
            .summary
            .push_str(" The trusted CI job reported all required policies passed.");
    }
    steps
}

async fn advance(
    server: &Server,
    repo: &Repository,
    row: &stored::Connection,
    target: cell::Target,
) -> Result<()> {
    let pipeline = &row.pipeline;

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
    let managed;
    enum Operation<'a> {
        Dispatch(&'a dyn Adapter),
        Import(&'a results::Reader),
    }
    let operation = if row.managed_label.is_some() || row.organization.is_some() {
        let Some(value) = managed::adapter(server, repo, row).await? else {
            return Ok(());
        };
        managed = value;
        match &managed {
            managed::Source::Pipeline(adapter) => Operation::Dispatch(adapter.as_ref()),
            managed::Source::Results(reader) => Operation::Import(reader),
        }
    } else if let Some(binding) = server.pipelines.binding(repo.id, pipeline) {
        Operation::Dispatch(binding.adapter.as_ref())
    } else {
        return Ok(());
    };
    let Some(mut run) = app::command_output(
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
    let provider = pipeline.provider;
    let now = u64::try_from(crate::cells::unix_now_ms().map_err(Error::Cell)?)
        .map_err(|_| Error::CellContract("Cell clock is negative"))?;
    let mut outcome = if now.saturating_sub(run.created_at) >= cell::RUN_MS {
        Outcome {
            build: run.build.clone(),
            url: run.details_url().map(str::to_owned),
            status: CheckStatus::Completed,
            conclusion: Some(CheckConclusion::TimedOut),
            summary: format!(
                "{} did not finish before the Crab run expired.",
                provider.name()
            ),
        }
    } else {
        match operation {
            Operation::Import(reader) => reader.poll(&run).await,
            Operation::Dispatch(adapter) => {
                let observed = observe(adapter, &run, || {
                    request(&auth.origin(), repo.id, &run, pipeline.reviewer)
                })
                .await;
                // The trusted step confirms before its build can pass, possibly after
                // this claim. Read the run again before blocking an unconfirmed pass.
                if !run.confirmed
                    && observed
                        .as_ref()
                        .is_ok_and(|build| build.status == CheckStatus::Completed)
                    && let Some((latest, _)) = app::query_output(
                        routed
                            .client
                            .query::<cell::Get>(routed.target, None, run.id)
                            .await,
                    )?
                {
                    run.confirmed = latest.confirmed;
                    run.results = latest.results;
                }
                outcome(provider, &run, observed)
            }
        }
    };
    let steps = policy_steps(row, &run, &mut outcome);
    app::command_output(
        routed
            .client
            .command::<cell::Save>(
                routed.target,
                app::mutation_identity()?,
                cell::SaveInput {
                    id: run.id,
                    lease: run.action_at,
                    build: outcome.build,
                    report: CheckReportInput {
                        status: super::super::checks::status_code(outcome.status),
                        conclusion: outcome
                            .conclusion
                            .map(super::super::checks::conclusion_code),
                        details_url: outcome.url,
                        output: CheckOutputRecord {
                            title: format!("{} · {}", provider.name(), row.name),
                            summary: format!("{}\n\nDispatch: `{}`", outcome.summary, run.id),
                            text: None,
                            steps,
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
    if required.is_empty() {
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
    if row.id != connection || !active(&server, &repo, &row).await? {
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

async fn active(server: &Server, repo: &Repository, row: &stored::Connection) -> Result<bool> {
    let shared = if row.organization.is_some() {
        managed::organization::options(server, repo).await?
    } else {
        vec![]
    };
    Ok(server.pipelines.active(repo.id, row, &shared))
}

pub(in crate::api) async fn installed(
    server: &Server,
    repo: &Repository,
) -> Result<Vec<(Uuid, [u8; 32])>> {
    let mut entries = server.pipelines.installed(repo.id);
    entries.extend(
        managed::organization::options(server, repo)
            .await?
            .into_iter()
            .map(|job| (job.id, job.revision)),
    );
    Ok(entries)
}

async fn sweep(
    server: &Server,
    repo: &Repository,
    before: Option<String>,
) -> Result<Option<String>> {
    let rows = connections(server, repo).await?;
    let shared = if rows.iter().any(|row| row.organization.is_some()) {
        managed::organization::options(server, repo).await?
    } else {
        vec![]
    };
    let rows: Vec<_> = rows
        .iter()
        .filter(|row| server.pipelines.active(repo.id, row, &shared))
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
                // The queue starts CI for its own candidates. Nothing else
                // tests a candidate prepared outside the queue.
                let Some((oid, required)) = pulls::candidate::prepared_checks(server, repo, item.number).await? else {
                    return Ok(());
                };
                for row in rows.iter().filter(|row| required.contains(&row.id)) {
                    advance(server, repo, row, cell::Target {
                        connection: row.id, pull: item.number, oid: oid.clone(), base: None,
                    }).await?;
                }
                Ok(())
            }.await;
            if let Err(error) = result {
                tracing::warn!(repository = %repo.id, pull = item.number, %error, "Pipeline run reconciliation deferred");
            }
        }
    }).await;
    Ok(page.next)
}

pub(crate) async fn run(server: Arc<Server>) -> crate::Result<()> {
    let mut cursors = BTreeMap::new();
    let mut offset = 0;
    let mut interval = tokio::time::interval(INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            () = server.cancellation.cancelled() => return Ok(()),
            _ = interval.tick() => {}
        }
        let mut repos = server.repositories.values();
        if repos.is_empty() {
            continue;
        }
        repos.sort_unstable_by_key(|repo| repo.id);
        cursors.retain(|id, _| repos.binary_search_by_key(id, |repo| repo.id).is_ok());
        // Rotate through the catalog so a freshly configured repository is
        // discovered on every replica with bounded work per reconciliation.
        let start = offset % repos.len();
        let count = repos.len().min(16);
        offset = (start + count) % repos.len();
        for index in 0..count {
            let repo = &repos[(start + index) % repos.len()];
            let id = repo.id;
            let before = cursors.remove(&id);
            let result = tokio::select! {
                () = server.cancellation.cancelled() => return Ok(()),
                result = sweep(&server, repo, before) => result,
            };
            match result {
                Ok(Some(next)) => {
                    cursors.insert(id, next);
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(repository = %id, %error, "Pipeline repository reconciliation deferred")
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
