use super::*;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub(crate) mod dispatches;
pub(crate) mod pipelines;

// v2 stores each connection's source under a tag. v1 rows came from
// unreleased builds and are not read.
const ACTIVE: &str = "ci/v2/connections";
const MAX_CONNECTIONS: usize = 16;
const DELIVERY_HISTORY_LIMIT: usize = 50;

/// External services that publish check runs through a repository connection.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(try_from = "String", into = "&'static str")]
pub(crate) enum Provider {
    GithubActions,
    Buildkite,
    CodeRabbit,
}

impl Provider {
    const ALL: [Self; 3] = [Self::GithubActions, Self::Buildkite, Self::CodeRabbit];

    /// Stable identifier used by stored connections and API responses.
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::GithubActions => "github_actions",
            Self::Buildkite => "buildkite",
            Self::CodeRabbit => "coderabbit",
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::GithubActions => "GitHub Actions",
            Self::Buildkite => "Buildkite",
            Self::CodeRabbit => "CodeRabbit",
        }
    }

    fn issuer(self) -> &'static str {
        match self {
            Self::GithubActions => "urn:crab:integration:github-actions",
            Self::Buildkite => "urn:crab:integration:buildkite",
            Self::CodeRabbit => "urn:crab:integration:coderabbit",
        }
    }

    fn author(self, connection: Uuid) -> RepositoryAuthor {
        RepositoryAuthor {
            issuer: self.issuer().into(),
            subject: connection.to_string(),
            name: self.name().into(),
        }
    }
}

impl From<Provider> for &'static str {
    fn from(provider: Provider) -> Self {
        provider.id()
    }
}

impl TryFrom<String> for Provider {
    type Error = &'static str;

    fn try_from(id: String) -> std::result::Result<Self, Self::Error> {
        Self::ALL
            .into_iter()
            .find(|provider| provider.id() == id)
            .ok_or("unknown integration provider")
    }
}

/// Providers that publish advisory reviews from a pipeline's review step.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(try_from = "Provider", into = "Provider")]
pub(crate) enum Reviewer {
    CodeRabbit,
}

impl Reviewer {
    pub(crate) const ALL: [Self; 1] = [Self::CodeRabbit];
}

impl From<Reviewer> for Provider {
    fn from(reviewer: Reviewer) -> Self {
        match reviewer {
            Reviewer::CodeRabbit => Self::CodeRabbit,
        }
    }
}

impl TryFrom<Provider> for Reviewer {
    type Error = &'static str;

    fn try_from(provider: Provider) -> std::result::Result<Self, Self::Error> {
        Self::ALL
            .into_iter()
            .find(|reviewer| Provider::from(*reviewer) == provider)
            .ok_or("integration provider does not publish reviews")
    }
}

/// Provider and connection that published a check run, if a connection did.
pub(crate) fn check_connection(issuer: &str, subject: &str) -> Option<(Provider, Uuid)> {
    let provider = Provider::ALL
        .into_iter()
        .find(|provider| provider.issuer() == issuer)?;
    Some((provider, Uuid::parse_str(subject).ok()?))
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Connection {
    pub id: Uuid,
    pub name: String,
    pub credential: Uuid,
    pub source: Source,
}

/// Where a connection's check results come from.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum Source {
    /// GitHub Actions workflow runs reported through webhooks.
    Workflow(Workflow),
    /// An operator-authorized pipeline that Crab starts and polls.
    Pipeline(pipelines::Pipeline),
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Workflow {
    pub github_repository: u64,
    pub id: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    app_managed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatch: Option<dispatches::Configuration>,
}

impl Workflow {
    pub(crate) fn app_managed(&self) -> bool {
        self.app_managed || self.dispatch.is_some()
    }
}

impl Connection {
    pub(crate) fn provider(&self) -> Provider {
        match &self.source {
            Source::Workflow(_) => Provider::GithubActions,
            Source::Pipeline(pipeline) => pipeline.provider,
        }
    }

    pub(crate) fn workflow(&self) -> Option<&Workflow> {
        match &self.source {
            Source::Workflow(workflow) => Some(workflow),
            Source::Pipeline(_) => None,
        }
    }

    pub(crate) fn pipeline(&self) -> Option<&pipelines::Pipeline> {
        match &self.source {
            Source::Pipeline(pipeline) => Some(pipeline),
            Source::Workflow(_) => None,
        }
    }

    pub(crate) fn dispatch(&self) -> Option<&dispatches::Configuration> {
        self.workflow()?.dispatch.as_ref()
    }
}

fn connections(context: &Transaction<'_>) -> crate::cells::Result<Vec<Connection>> {
    Ok(context.document(ACTIVE)?.unwrap_or_default())
}

pub(crate) struct List;
impl Read for List {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 405;
    type Input = ();
    type Output = Vec<Connection>;

    fn execute(context: &mut Transaction<'_>, _: ()) -> crate::cells::Result<Self::Output> {
        connections(context)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Change {
    Connect {
        id: Uuid,
        name: String,
        github_repository: u64,
        workflow: u64,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        app_managed: bool,
    },
    ConnectPipeline {
        id: Uuid,
        name: String,
        pipeline: pipelines::Pipeline,
    },
    Dispatch {
        id: Uuid,
        expected: Uuid,
        previous: Option<Uuid>,
        dispatch: Option<dispatches::Configuration>,
    },
    Rotate {
        id: Uuid,
        expected: Uuid,
        credential: Uuid,
    },
    Disconnect {
        id: Uuid,
        expected: Uuid,
    },
}

#[derive(Deserialize, Serialize)]
pub(crate) enum Changed {
    Saved(Connection),
    Disconnected,
    Conflict,
    NotFound,
    AtCapacity,
    Archived,
}

pub(crate) struct Edit;
impl Mutation for Edit {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 405;
    type Input = Change;
    type Output = Changed;

    fn execute(
        context: &mut Transaction<'_>,
        input: Change,
    ) -> crate::cells::Result<MutationResult<Changed>> {
        use MutationResult::{Rejected, Success};
        let mut rows = connections(context)?;
        let saved = match input {
            Change::Connect {
                id,
                name,
                github_repository,
                workflow,
                app_managed,
            } => {
                validate_number(github_repository)?;
                validate_number(workflow)?;
                let source = Source::Workflow(Workflow {
                    github_repository,
                    id: workflow,
                    app_managed,
                    dispatch: None,
                });
                return connect(context, rows, id, name, source);
            }
            Change::ConnectPipeline { id, name, pipeline } => {
                return connect(context, rows, id, name, Source::Pipeline(pipeline));
            }
            Change::Dispatch {
                id,
                expected,
                previous,
                dispatch,
            } => {
                if dispatch.as_ref().is_some_and(|config| !config.valid()) {
                    return Err(crate::cells::Error::Invalid(
                        "Invalid GitHub Actions dispatch settings",
                    ));
                }
                let Some(current) = rows.iter_mut().find(|row| row.id == id) else {
                    return Ok(Rejected(Changed::NotFound));
                };
                if current.credential != expected {
                    return Ok(Rejected(Changed::Conflict));
                }
                let Source::Workflow(workflow) = &mut current.source else {
                    return Ok(Rejected(Changed::Conflict));
                };
                if workflow.dispatch == dispatch {
                    return Ok(Success(Changed::Saved(current.clone())));
                }
                if workflow.dispatch.as_ref().map(|config| config.id) != previous
                    || dispatch
                        .as_ref()
                        .is_some_and(|config| previous == Some(config.id))
                {
                    return Ok(Rejected(Changed::Conflict));
                }
                if settings::archived(context)? {
                    return Ok(Rejected(Changed::Archived));
                }
                // A removed dispatch generation cannot reauthorize an old run.
                if let Some(previous) = previous {
                    context
                        .put_document(&format!("ci/v1/dispatch-retired/{id}/{previous}"), &true)?;
                }
                if let Some(config) = &dispatch
                    && context
                        .document::<bool>(&format!("ci/v1/dispatch-retired/{id}/{}", config.id))?
                        .is_some()
                {
                    return Ok(Rejected(Changed::Conflict));
                }
                // A workflow that used the operator's App cannot regain a
                // per-connection signing key when queue dispatch is cleared.
                workflow.app_managed = workflow.app_managed() || dispatch.is_some();
                workflow.dispatch = dispatch;
                Changed::Saved(current.clone())
            }
            Change::Rotate {
                id,
                expected,
                credential,
            } => {
                let Some(current) = rows.iter_mut().find(|row| row.id == id) else {
                    return Ok(Rejected(Changed::NotFound));
                };
                if current.credential == credential {
                    return Ok(Success(Changed::Saved(current.clone())));
                }
                if current.credential != expected
                    || context
                        .document::<bool>(&retired(id, credential))?
                        .is_some()
                {
                    return Ok(Rejected(Changed::Conflict));
                }
                context.put_document(&retired(id, expected), &true)?;
                current.credential = credential;
                if let Source::Workflow(Workflow {
                    dispatch: Some(config),
                    ..
                }) = &mut current.source
                {
                    context.put_document(
                        &format!("ci/v1/dispatch-retired/{id}/{}", config.id),
                        &true,
                    )?;
                    config.id = Uuid::now_v7();
                }
                Changed::Saved(current.clone())
            }
            Change::Disconnect { id, expected } => {
                let Some(index) = rows.iter().position(|row| row.id == id) else {
                    return Ok(if context.document::<bool>(&revoked(id))?.is_some() {
                        Success(Changed::Disconnected)
                    } else {
                        Rejected(Changed::NotFound)
                    });
                };
                if rows[index].credential != expected {
                    return Ok(Rejected(Changed::Conflict));
                }
                context.put_document(&revoked(id), &true)?;
                context.delete_document(&history_key(id))?;
                rows.remove(index);
                Changed::Disconnected
            }
        };
        context.put_document(ACTIVE, &rows)?;
        Ok(Success(saved))
    }
}

/// Stores a new connection. A replay of the same request returns the stored row.
fn connect(
    context: &mut Transaction<'_>,
    mut rows: Vec<Connection>,
    id: Uuid,
    name: String,
    source: Source,
) -> crate::cells::Result<MutationResult<Changed>> {
    use MutationResult::{Rejected, Success};
    checks::validate_name(&name)?;
    let row = Connection {
        id,
        name,
        credential: id,
        source,
    };
    if let Some(current) = rows.iter().find(|current| current.id == id) {
        return Ok(if *current == row {
            Success(Changed::Saved(row))
        } else {
            Rejected(Changed::Conflict)
        });
    }
    // One connection per operator binding keeps each dispatched run
    // attributable to a single required check.
    let bound = row.pipeline().is_some_and(|new| {
        rows.iter().any(|current| {
            current
                .pipeline()
                .is_some_and(|old| old.binding == new.binding)
        })
    });
    if id.is_nil() || bound || context.document::<bool>(&revoked(id))?.is_some() {
        return Ok(Rejected(Changed::Conflict));
    }
    if settings::archived(context)? {
        return Ok(Rejected(Changed::Archived));
    }
    if rows.len() >= MAX_CONNECTIONS {
        return Ok(Rejected(Changed::AtCapacity));
    }
    rows.push(row.clone());
    context.put_document(ACTIVE, &rows)?;
    Ok(Success(Changed::Saved(row)))
}

fn revoked(id: Uuid) -> String {
    format!("ci/v1/revoked/{id}")
}

fn retired(id: Uuid, credential: Uuid) -> String {
    format!("ci/v1/retired/{id}/{credential}")
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Delivery {
    pub connection: Uuid,
    pub id: Uuid,
    pub digest: [u8; 32],
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub app_managed: bool,
}

impl Delivery {
    fn key(&self) -> String {
        let scope = if self.app_managed {
            "app-deliveries"
        } else {
            "deliveries"
        };
        format!("ci/v1/{scope}/{}/{}", self.connection, self.id)
    }
}

pub(crate) struct Receipt;
impl Read for Receipt {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 406;
    type Input = Delivery;
    type Output = Option<bool>;

    fn execute(
        context: &mut Transaction<'_>,
        input: Delivery,
    ) -> crate::cells::Result<Self::Output> {
        Ok(context
            .document::<[u8; 32]>(&input.key())?
            .map(|digest| digest == input.digest))
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DeliverySummary {
    pub id: Uuid,
    pub received_at_ms: u64,
    pub oid: String,
    pub run_number: u64,
    pub attempt: u64,
    pub status: u8,
    pub conclusion: Option<u8>,
    pub details_url: Option<String>,
    pub updated_check: bool,
    #[serde(default)]
    pub can_retry: bool,
}

fn history_key(connection: Uuid) -> String {
    format!("ci/v1/delivery-history/{connection}")
}

pub(crate) struct DeliveryHistory;
impl Read for DeliveryHistory {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 429;
    type Input = Uuid;
    type Output = Option<Vec<DeliverySummary>>;

    fn execute(context: &mut Transaction<'_>, id: Uuid) -> crate::cells::Result<Self::Output> {
        if !connections(context)?.iter().any(|row| row.id == id) {
            return Ok(None);
        }
        Ok(Some(
            context.document(&history_key(id))?.unwrap_or_default(),
        ))
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Report {
    pub delivery: Delivery,
    pub credential: Uuid,
    pub github_repository: u64,
    pub workflow: u64,
    pub run_id: u64,
    pub run_number: u64,
    pub attempt: u64,
    pub oid: String,
    pub report: CheckReportInput,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatch: Option<Uuid>,
}

#[derive(Deserialize, Serialize)]
struct Cursor {
    run_id: u64,
    order: (u64, u64),
    status: u8,
    conclusion: Option<u8>,
    number: u64,
    version: u64,
}

fn run_key(id: Uuid, workflow: &Workflow, oid: &str, generation: Option<Uuid>) -> String {
    if let Some(generation) = generation {
        return format!("ci/v1/dispatched-runs/{id}/{generation}/{oid}");
    }
    let scope = if workflow.app_managed() {
        "app-runs"
    } else {
        "runs"
    };
    format!("ci/v1/{scope}/{id}/{oid}")
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RequiredConnection {
    pub id: Uuid,
    pub name: String,
    pub provider: Provider,
    pub run: Option<checks::required::Run>,
}

pub(super) fn required_connections(
    context: &mut Transaction<'_>,
    oid: &str,
    input: &checks::required::Input,
    candidate: bool,
    include_evidence: bool,
) -> crate::cells::Result<Vec<RequiredConnection>> {
    let required = &input.connections;
    if required.is_empty() {
        return Ok(Vec::new());
    }
    if required.len() > MAX_CONNECTIONS * (super::rulesets::MAX_RULESETS + 1) {
        return Err(crate::cells::Error::Invalid(
            "Too many required integrations",
        ));
    }
    let active = connections(context)?;
    // An active connection and its selected exact-commit attempt must
    // come from the same repository Cell snapshot at publication.
    active
        .into_iter()
        .filter(|row| required.contains(&row.id))
        .map(|row| {
            let run = match &row.source {
                Source::Workflow(workflow) => workflow_result(
                    context,
                    row.id,
                    workflow,
                    oid,
                    candidate && input.queued_candidate,
                    include_evidence,
                )?,
                // A pipeline whose operator binding changed or was removed
                // cannot satisfy the rule with results it reported earlier.
                Source::Pipeline(pipeline)
                    if input
                        .pipelines
                        .contains(&(pipeline.binding, pipeline.revision)) =>
                {
                    pipelines::required_result(
                        context,
                        &row,
                        input.pull,
                        oid,
                        candidate,
                        include_evidence,
                    )?
                }
                Source::Pipeline(_) => None,
            };
            Ok(RequiredConnection {
                provider: row.provider(),
                id: row.id,
                name: row.name,
                run,
            })
        })
        .collect()
}

fn workflow_result(
    context: &mut Transaction<'_>,
    id: Uuid,
    workflow: &Workflow,
    oid: &str,
    queued_candidate: bool,
    include_evidence: bool,
) -> crate::cells::Result<Option<checks::required::Run>> {
    let generation = workflow
        .dispatch
        .as_ref()
        .filter(|_| queued_candidate)
        .map(|config| config.id);
    let Some(cursor) = context.document::<Cursor>(&run_key(id, workflow, oid, generation))? else {
        return Ok(None);
    };
    let detail = GetCheckRun::execute(
        context,
        CheckRunKey {
            oid: oid.to_owned(),
            number: cursor.number,
            baseline: None,
        },
    )?
    .ok_or(crate::cells::Error::Invalid(
        "Required workflow result is missing",
    ))?;
    if detail.run.version != cursor.version
        || check_connection(&detail.run.author.issuer, &detail.run.author.subject)
            != Some((Provider::GithubActions, id))
    {
        return Err(crate::cells::Error::Invalid(
            "Required workflow result changed outside its connection",
        ));
    }
    Ok(Some(checks::required::Run::from_record(
        detail.run,
        include_evidence,
    )))
}

#[derive(Deserialize, Serialize)]
pub(crate) enum Reported {
    Recorded,
    Conflict,
    Revoked,
    AtCapacity,
    Archived,
}

pub(crate) struct Record;
impl Mutation for Record {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 406;
    type Input = Report;
    type Output = Reported;

    fn execute(
        context: &mut Transaction<'_>,
        input: Report,
    ) -> crate::cells::Result<MutationResult<Reported>> {
        use MutationResult::{Rejected, Success};
        let id = input.delivery.connection;
        let Some(Connection {
            name,
            credential,
            source: Source::Workflow(workflow),
            ..
        }) = connections(context)?.into_iter().find(|row| row.id == id)
        else {
            return Ok(Rejected(Reported::Revoked));
        };
        if credential != input.credential
            || workflow.app_managed() != input.delivery.app_managed
            || workflow.github_repository != input.github_repository
            || workflow.id != input.workflow
        {
            return Ok(Rejected(Reported::Revoked));
        }
        let receipt = input.delivery.key();
        if let Some(digest) = context.document::<[u8; 32]>(&receipt)? {
            return Ok(if digest == input.delivery.digest {
                Success(Reported::Recorded)
            } else {
                Rejected(Reported::Conflict)
            });
        }
        if settings::archived(context)? {
            return Ok(Rejected(Reported::Archived));
        }
        checks::validate_commit(&input.oid)?;
        for number in [input.run_id, input.run_number, input.attempt] {
            validate_number(number)?;
        }
        let identity_scope = if input.delivery.app_managed {
            "app-run-identities"
        } else {
            "run-identities"
        };
        let identity = format!("ci/v1/{identity_scope}/{id}/{}", input.run_id);
        let origin = (input.oid.as_str(), input.run_number);
        if let Some(saved) = context.document::<(String, u64)>(&identity)? {
            if (saved.0.as_str(), saved.1) != origin {
                return Ok(Rejected(Reported::Conflict));
            }
        } else {
            context.put_document(&identity, &origin)?;
        }
        let generation = if let Some(request) = input.dispatch {
            let Some(generation) = dispatches::bind(
                context,
                &dispatches::Key {
                    connection: id,
                    oid: input.oid.clone(),
                },
                request,
                input.run_id,
            )?
            else {
                return Ok(Rejected(Reported::Revoked));
            };
            Some(generation)
        } else {
            None
        };
        let key = run_key(id, &workflow, &input.oid, generation);
        let order = (input.run_number, input.attempt);
        let current = context.document::<Cursor>(&key)?;
        let same_run = current.as_ref().filter(|row| row.order == order);
        if same_run.is_some_and(|row| {
            row.run_id != input.run_id
                || (row.status == 2
                    && input.report.status == 2
                    && row.conclusion != input.report.conclusion)
        }) {
            return Ok(Rejected(Reported::Conflict));
        }
        // GitHub retries and reordered events cannot downgrade a run or allow
        // an older attempt to replace the result used by branch protection.
        let stale = current.as_ref().is_some_and(|row| row.order > order)
            || same_run.is_some_and(|row| row.status >= input.report.status);
        let summary = DeliverySummary {
            id: input.delivery.id,
            received_at_ms: timestamp(context.now_ms())?,
            oid: input.oid.clone(),
            run_number: input.run_number,
            attempt: input.attempt,
            status: input.report.status,
            conclusion: input.report.conclusion,
            details_url: input.report.details_url.clone(),
            updated_check: !stale,
            can_retry: false,
        };
        if !stale {
            let cursor = Cursor {
                run_id: input.run_id,
                order,
                status: input.report.status,
                conclusion: input.report.conclusion,
                number: 0,
                version: 0,
            };
            let actor = Provider::GithubActions.author(id);
            let submission_id = *Uuid::now_v7().as_bytes();
            let detail = if let Some(current) = same_run {
                match UpdateCheckRun::execute(
                    context,
                    UpdateCheckRunInput {
                        submission_id,
                        actor,
                        oid: input.oid,
                        number: current.number,
                        version: current.version,
                        report: input.report,
                    },
                )? {
                    Success(UpdateCheckRunOutcome::Updated(detail)) => detail,
                    _ => {
                        return Err(crate::cells::Error::Invalid(
                            "CI check update did not match its run",
                        ));
                    }
                }
            } else {
                match CreateCheckRun::execute(
                    context,
                    CreateCheckRunInput {
                        submission_id,
                        author: actor,
                        oid: input.oid,
                        name,
                        report: input.report,
                        scan: None,
                    },
                )? {
                    Success(CreateCheckRunOutcome::Created(detail)) => detail,
                    Rejected(CreateCheckRunOutcome::RunLimit) => {
                        return Ok(Rejected(Reported::AtCapacity));
                    }
                    _ => {
                        return Err(crate::cells::Error::Invalid(
                            "CI check creation did not match its run",
                        ));
                    }
                }
            };
            context.put_document(
                &key,
                &Cursor {
                    number: detail.run.number,
                    version: detail.run.version,
                    ..cursor
                },
            )?;
        }
        // History, the check and the deduplication receipt commit together.
        // Trimming history does not drop an old delivery's receipt.
        let history = history_key(id);
        let mut recent: Vec<DeliverySummary> = context.document(&history)?.unwrap_or_default();
        recent.truncate(DELIVERY_HISTORY_LIMIT - 1);
        recent.insert(0, summary);
        context.put_document(&history, &recent)?;
        context.put_document(&receipt, &input.delivery.digest)?;
        Ok(Success(Reported::Recorded))
    }
}
