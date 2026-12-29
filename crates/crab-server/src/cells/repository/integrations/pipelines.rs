use super::*;

pub(crate) const LEASE_MS: u64 = 30_000;
pub(crate) const RUN_MS: u64 = 24 * 60 * 60 * 1000;

/// An operator-authorized pipeline that Crab starts for each pull request head.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Pipeline {
    pub provider: Provider,
    pub binding: Uuid,
    // The server sets this from the operator binding on connect. A changed
    // binding cannot start runs or count results for an older connection.
    #[serde(default)]
    pub revision: [u8; 32],
    pub reviewer: Option<Reviewer>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Target {
    pub connection: Uuid,
    pub pull: u64,
    pub oid: String,
    // A review uses the live comparison base. Candidate checkouts need only
    // the synthetic commit and always belong to the upstream repository.
    pub base: Option<String>,
}

impl Target {
    fn key(&self, credential: Uuid) -> String {
        let Self {
            connection,
            pull,
            oid,
            base,
        } = self;
        format!(
            "ci/v1/pipeline-target/{connection}/{credential}/{pull}/{oid}/{}",
            base.as_deref().unwrap_or("candidate")
        )
    }

    fn check_key(&self, credential: Uuid) -> String {
        check_key(
            self.connection,
            credential,
            self.pull,
            &self.oid,
            self.base.is_none(),
        )
    }
}

fn check_key(connection: Uuid, credential: Uuid, pull: u64, oid: &str, candidate: bool) -> String {
    format!("ci/v1/pipeline-check/{connection}/{credential}/{pull}/{oid}/{candidate}")
}

/// The ID assigned by the provider. Built-in providers use numeric IDs.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(untagged)]
pub(crate) enum BuildId {
    Number(u64),
    Opaque(String),
}

impl BuildId {
    pub(crate) fn valid(&self) -> bool {
        match self {
            Self::Number(number) => validate_number(*number).is_ok(),
            Self::Opaque(id) => {
                !id.is_empty() && id.len() <= 128 && id.bytes().all(|byte| byte.is_ascii_graphic())
            }
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Run {
    pub id: Uuid,
    pub target: Target,
    pub credential: Uuid,
    pub created_at: u64,
    pub action_at: u64,
    pub build: Option<BuildId>,
    pub attempts: u8,
    /// The trusted CI step reported testing exactly `target.oid`.
    pub confirmed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub results: Vec<policies::Decision>,
    check: Option<CheckRunRecord>,
    review_digest: Option<[u8; 32]>,
}

fn run_key(id: Uuid) -> String {
    format!("ci/v1/pipeline-run/{id}")
}

fn active(
    context: &Transaction<'_>,
    id: Uuid,
    credential: Uuid,
) -> crate::cells::Result<Option<Connection>> {
    if settings::archived(context)? {
        return Ok(None);
    }
    let Some(row) = connections(context)?
        .into_iter()
        .find(|row| row.id == id && row.credential == credential)
    else {
        return Ok(None);
    };
    Ok(row.configured(context)?.then_some(row))
}

pub(crate) struct Get;

impl Read for Get {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6000;
    type Input = Uuid;
    type Output = Option<(Run, Connection)>;

    fn execute(context: &mut Transaction<'_>, id: Uuid) -> crate::cells::Result<Self::Output> {
        let Some(run) = context.document::<Run>(&run_key(id))? else {
            return Ok(None);
        };
        if context.document::<Uuid>(&run.target.key(run.credential))? != Some(id) {
            return Ok(None);
        }
        Ok(active(context, run.target.connection, run.credential)?
            .map(|connection| (run, connection)))
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct TargetKey {
    pub credential: Uuid,
    pub target: Target,
}

pub(crate) struct Due;

impl Read for Due {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6001;
    type Input = TargetKey;
    type Output = bool;

    fn execute(context: &mut Transaction<'_>, key: TargetKey) -> crate::cells::Result<bool> {
        if active(context, key.target.connection, key.credential)?.is_none() {
            return Ok(false);
        }
        let Some(id) = context.document::<Uuid>(&key.target.key(key.credential))? else {
            return Ok(true);
        };
        let run = context
            .document::<Run>(&run_key(id))?
            .ok_or(crate::cells::Error::Invalid("Missing pipeline run"))?;
        Ok(run.ready(timestamp(context.now_ms())?))
    }
}

impl Run {
    fn ready(&self, now: u64) -> bool {
        self.action_at <= now && self.check.as_ref().is_none_or(|check| check.status != 2)
    }

    /// The provider build page that the run's check last linked.
    pub(crate) fn details_url(&self) -> Option<&str> {
        self.check.as_ref()?.details_url.as_deref()
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct ClaimInput {
    pub target: Target,
    pub credential: Uuid,
    pub request: Uuid,
}

pub(crate) struct Claim;

impl Mutation for Claim {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6000;
    type Input = ClaimInput;
    type Output = Option<Run>;

    fn execute(
        context: &mut Transaction<'_>,
        input: ClaimInput,
    ) -> crate::cells::Result<MutationResult<Self::Output>> {
        use MutationResult::{Rejected, Success};
        let ClaimInput {
            target,
            credential,
            request,
        } = input;
        checks::validate_commit(&target.oid)?;
        if let Some(base) = &target.base {
            checks::validate_commit(base)?;
        }
        validate_number(target.pull)?;
        if active(context, target.connection, credential)?.is_none() {
            return Ok(Rejected(None));
        }
        let now = timestamp(context.now_ms())?;
        let key = target.key(credential);
        let previous: Option<Uuid> = context.document(&key)?;
        let mut run = if let Some(id) = previous {
            context
                .document::<Run>(&run_key(id))?
                .ok_or(crate::cells::Error::Invalid("Missing pipeline run"))?
        } else {
            Run {
                id: request,
                target,
                credential,
                created_at: now,
                action_at: 0,
                build: None,
                attempts: 0,
                confirmed: false,
                results: vec![],
                check: None,
                review_digest: None,
            }
        };
        if !run.ready(now) {
            return Ok(Rejected(None));
        }
        run.action_at = now.saturating_add(LEASE_MS);
        if run.build.is_none() {
            run.attempts = run.attempts.saturating_add(1);
        }
        context.put_document(&run_key(run.id), &run)?;
        if previous.is_none() {
            context.put_document(&key, &run.id)?;
        }
        Ok(Success(Some(run)))
    }
}

#[derive(Deserialize, Serialize)]
struct ResultIndex {
    dispatch: Uuid,
    created_at: u64,
    check: CheckRunRecord,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct SaveInput {
    pub id: Uuid,
    pub lease: u64,
    pub build: Option<BuildId>,
    pub report: CheckReportInput,
}

pub(crate) struct Save;

impl Mutation for Save {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6001;
    type Input = SaveInput;
    type Output = bool;

    fn execute(
        context: &mut Transaction<'_>,
        input: SaveInput,
    ) -> crate::cells::Result<MutationResult<bool>> {
        use MutationResult::{Rejected, Success};
        let Some((mut run, connection)) = Get::execute(context, input.id)? else {
            return Ok(Rejected(false));
        };
        if run.action_at != input.lease
            || run
                .build
                .as_ref()
                .is_some_and(|saved| input.build.as_ref() != Some(saved))
            || run.check.as_ref().is_some_and(|check| check.status == 2)
        {
            return Ok(Rejected(false));
        }
        if input.build.as_ref().is_some_and(|build| !build.valid()) {
            return Err(crate::cells::Error::Invalid("invalid pipeline build ID"));
        }
        let discovered_build = run.build.is_none() && input.build.is_some();
        run.build = input.build;
        // Recovery can discover the provider ID or link while both reports are queued.
        if run.check.as_ref().is_none_or(|check| {
            check.status < input.report.status
                || (check.status == input.report.status
                    && (discovered_build || check.details_url != input.report.details_url))
        }) {
            let check = save_check(
                context,
                connection.pipeline.provider.author(connection.id),
                run.target.oid.clone(),
                connection.name.clone(),
                run.check.as_ref(),
                input.report,
            )?;
            let key = run.target.check_key(run.credential);
            if context.document::<ResultIndex>(&key)?.is_none_or(|record| {
                (record.created_at, record.dispatch) <= (run.created_at, run.id)
            }) {
                context.put_document(
                    &key,
                    &ResultIndex {
                        dispatch: run.id,
                        created_at: run.created_at,
                        check: check.clone(),
                    },
                )?;
            }
            let history = history_key(connection.id);
            let mut recent: Vec<RunSummary> = context.document(&history)?.unwrap_or_default();
            recent.retain(|row| row.id != run.id);
            recent.truncate(RUN_HISTORY_LIMIT - 1);
            recent.insert(
                0,
                RunSummary {
                    id: run.id,
                    updated_at_ms: check.updated_at_ms,
                    oid: check.oid.clone(),
                    build: run.build.clone(),
                    attempt: u64::from(run.attempts),
                    status: check.status,
                    conclusion: check.conclusion,
                    details_url: check.details_url.clone(),
                    can_retry: run.target.base.is_some() && check.status == 2,
                },
            );
            context.put_document(&history, &recent)?;
            run.check = Some(check);
        }
        context.put_document(&run_key(run.id), &run)?;
        Ok(Success(true))
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct RetryInput {
    pub connection: Uuid,
    pub previous: Uuid,
    pub request: Uuid,
}

pub(crate) struct Retry;

impl Mutation for Retry {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6003;
    type Input = RetryInput;
    type Output = bool;

    fn execute(
        context: &mut Transaction<'_>,
        input: RetryInput,
    ) -> crate::cells::Result<MutationResult<bool>> {
        use MutationResult::{Rejected, Success};
        let Some(previous) = context.document::<Run>(&run_key(input.previous))? else {
            return Ok(Rejected(false));
        };
        if previous.target.connection != input.connection
            || previous.target.base.is_none()
            || previous
                .check
                .as_ref()
                .is_none_or(|check| check.status != 2)
            || active(context, input.connection, previous.credential)?.is_none()
            || input.request.is_nil()
            || input.previous == input.request
        {
            return Ok(Rejected(false));
        }
        let key = previous.target.key(previous.credential);
        let current = context.document::<Uuid>(&key)?;
        if current == Some(input.request) {
            return Ok(Success(true));
        }
        if current != Some(input.previous)
            || context.document::<Run>(&run_key(input.request))?.is_some()
        {
            return Ok(Rejected(false));
        }
        let history = history_key(input.connection);
        let mut recent: Vec<RunSummary> = context.document(&history)?.unwrap_or_default();
        if let Some(row) = recent.iter_mut().find(|row| row.id == input.previous) {
            row.can_retry = false;
            context.put_document(&history, &recent)?;
        }
        let expected = previous.target.check_key(previous.credential);
        if context
            .document::<ResultIndex>(&expected)?
            .is_some_and(|record| record.dispatch == previous.id)
        {
            context.delete_document(&expected)?;
        }
        let run = Run {
            id: input.request,
            target: previous.target,
            credential: previous.credential,
            created_at: timestamp(context.now_ms())?,
            action_at: 0,
            build: None,
            attempts: 0,
            confirmed: false,
            results: vec![],
            check: None,
            review_digest: None,
        };
        context.put_document(&run_key(run.id), &run)?;
        context.put_document(&key, &run.id)?;
        Ok(Success(true))
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct ConfirmInput {
    pub results: Vec<policies::Decision>,
    pub id: Uuid,
    pub oid: String,
}

/// Records that the trusted CI step tested the run's exact commit.
pub(crate) struct Confirm;

impl Mutation for Confirm {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6004;
    type Input = ConfirmInput;
    type Output = bool;

    fn execute(
        context: &mut Transaction<'_>,
        input: ConfirmInput,
    ) -> crate::cells::Result<MutationResult<bool>> {
        use MutationResult::{Rejected, Success};
        let Some((mut run, connection)) = Get::execute(context, input.id)? else {
            return Ok(Rejected(false));
        };
        if run.target.oid != input.oid
            || !policies::complete(&connection.policies, &input.results)
            || !input.results.iter().all(|result| {
                result.applies_to(
                    &input.oid,
                    run.target.base.as_deref(),
                    connection.retrieval.as_ref(),
                )
            })
        {
            return Ok(Rejected(false));
        }
        if run.confirmed {
            return Ok(if run.results == input.results {
                Success(true)
            } else {
                Rejected(false)
            });
        }
        // A result decided without the confirmation stays decided.
        if run.check.as_ref().is_some_and(|check| check.status == 2) {
            return Ok(Rejected(false));
        }
        run.confirmed = true;
        run.results = input.results;
        context.put_document(&run_key(run.id), &run)?;
        Ok(Success(true))
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct ReviewInput {
    pub id: Uuid,
    pub digest: [u8; 32],
    pub report: CheckReportInput,
}

pub(crate) struct Review;

impl Mutation for Review {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6002;
    type Input = ReviewInput;
    type Output = bool;

    fn execute(
        context: &mut Transaction<'_>,
        input: ReviewInput,
    ) -> crate::cells::Result<MutationResult<bool>> {
        use MutationResult::{Rejected, Success};
        let Some((mut run, connection)) = Get::execute(context, input.id)? else {
            return Ok(Rejected(false));
        };
        let Some(reviewer) = connection.pipeline.reviewer else {
            return Ok(Rejected(false));
        };
        let reviewer = Provider::from(reviewer);
        if run.target.base.is_none() || run.build.is_none() {
            return Ok(Rejected(false));
        }
        if let Some(saved) = run.review_digest {
            return Ok(if saved == input.digest {
                Success(true)
            } else {
                Rejected(false)
            });
        }
        save_check(
            context,
            reviewer.author(connection.id),
            run.target.oid.clone(),
            reviewer.name().into(),
            None,
            input.report,
        )?;
        run.review_digest = Some(input.digest);
        context.put_document(&run_key(run.id), &run)?;
        Ok(Success(true))
    }
}

fn save_check(
    context: &mut Transaction<'_>,
    actor: RepositoryAuthor,
    oid: String,
    name: String,
    previous: Option<&CheckRunRecord>,
    report: CheckReportInput,
) -> crate::cells::Result<CheckRunRecord> {
    let submission_id = *Uuid::now_v7().as_bytes();
    if let Some(previous) = previous {
        if let MutationResult::Success(UpdateCheckRunOutcome::Updated(detail)) =
            UpdateCheckRun::execute(
                context,
                UpdateCheckRunInput {
                    submission_id,
                    actor,
                    oid,
                    number: previous.number,
                    version: previous.version,
                    report,
                },
            )?
        {
            return Ok(detail.run);
        }
    } else if let MutationResult::Success(CreateCheckRunOutcome::Created(detail)) =
        CreateCheckRun::execute(
            context,
            CreateCheckRunInput {
                submission_id,
                author: actor,
                oid,
                name,
                report,
                scan: None,
            },
        )?
    {
        return Ok(detail.run);
    }
    Err(crate::cells::Error::Invalid(
        "Pipeline check could not be recorded",
    ))
}

// Promotion and rollback use the same active, immutable comparison as
// required checks. A retry or credential rotation invalidates the old run.
pub(in crate::cells::repository) fn release_approval(
    context: &mut Transaction<'_>,
    id: Uuid,
    commit: &str,
) -> crate::cells::Result<Option<(Uuid, policies::Retrieval)>> {
    let Some((run, connection)) = Get::execute(context, id)? else {
        return Ok(None);
    };
    let current = context.document::<ResultIndex>(&run.target.check_key(run.credential))?;
    let Some(base) = run.target.base.as_deref() else {
        return Ok(None);
    };
    if !run.confirmed
        || run.target.oid != commit
        || current.is_none_or(|record| {
            record.dispatch != id || record.check.status != 2 || record.check.conclusion != Some(5)
        })
        || !policies::complete(&connection.policies, &run.results)
        || !run.results.iter().all(|decision| {
            decision.state == policies::State::Success
                && decision.applies_to(commit, Some(base), connection.retrieval.as_ref())
        })
    {
        return Ok(None);
    }
    Ok(run
        .results
        .into_iter()
        .find_map(|decision| decision.retrieval)
        .map(|report| (connection.id, report)))
}

pub(super) fn required_result(
    context: &Transaction<'_>,
    connection: &Connection,
    input: &checks::required::Input,
    oid: &str,
    candidate: bool,
    include_evidence: bool,
) -> crate::cells::Result<Option<checks::required::Run>> {
    let key = check_key(
        connection.id,
        connection.credential,
        input.pull,
        oid,
        candidate,
    );
    let Some(record) = context.document::<ResultIndex>(&key)? else {
        return Ok(None);
    };
    // A comparison is a property of both revisions. A head-only check index
    // must not reuse a green verdict after the target or queue prefix moved.
    if connection
        .policies
        .iter()
        .any(|id| policies::requires_comparison(id))
    {
        let Some(comparison) = &input.comparison else {
            return Ok(None);
        };
        let base = if candidate {
            comparison
                .queue
                .as_ref()
                .map_or(&comparison.base, |queue| &queue.prefix)
        } else {
            &comparison.base
        };
        let Some(run) = context.document::<Run>(&run_key(record.dispatch))? else {
            return Ok(None);
        };
        if !run.confirmed
            || !policies::complete(&connection.policies, &run.results)
            || !run
                .results
                .iter()
                .all(|item| item.applies_to(oid, Some(base), connection.retrieval.as_ref()))
        {
            return Ok(None);
        }
    }
    Ok(Some(checks::required::Run::from_record(
        record.check,
        include_evidence,
    )))
}
