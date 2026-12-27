use super::storage::{head_repository, store_head_repository};
use super::*;
use crate::cells::repository::actions::pull::{self as actions, Activity};
use crate::cells::repository::collaboration::{
    Subject, SubjectKind, Target,
    activity::{self, Action},
    creation,
    links::branches::promotion::cross,
};

pub(crate) struct CreatePull;

impl Mutation for CreatePull {
    const CLASS: &'static str = crate::cells::repository::CLASS;
    const ID: u32 = 16;
    type Input = CreatePullInput;
    type Output = CreatePullOutcome;

    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> crate::cells::Result<MutationResult<Self::Output>> {
        write_pull(context, input, None, None)
    }
}

pub(crate) struct CreatePullWithLinks;

impl Mutation for CreatePullWithLinks {
    const CLASS: &'static str = crate::cells::repository::CLASS;
    const ID: u32 = 475;
    type Input = (CreatePullInput, cross::Batch);
    type Output = CreatePullOutcome;

    fn execute(
        context: &mut Transaction<'_>,
        (input, links): Self::Input,
    ) -> crate::cells::Result<MutationResult<Self::Output>> {
        write_pull(context, input, None, Some(links))
    }
}

pub(crate) struct RejectStalePullComparison;

impl Mutation for RejectStalePullComparison {
    const CLASS: &'static str = crate::cells::repository::CLASS;
    const ID: u32 = 400;
    type Input = CreatePullInput;
    type Output = CreatePullOutcome;

    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> crate::cells::Result<MutationResult<Self::Output>> {
        write_pull(
            context,
            input,
            Some(creation::Failure::ComparisonChanged),
            None,
        )
    }
}

fn write_pull(
    context: &mut Transaction<'_>,
    input: CreatePullInput,
    rejection: Option<creation::Failure>,
    cross_links: Option<cross::Batch>,
) -> crate::cells::Result<MutationResult<CreatePullOutcome>> {
    if settings::archived(context)? {
        return Ok(MutationResult::Rejected(CreatePullOutcome::Archived));
    }
    lifecycle::ensure_ready(context)?;
    validate_create_pull(&input)?;
    input.metadata.selection.validate()?;
    let digest = create_pull_digest(&input);
    match submitted_pull(context, input.submission_id, digest) {
        Ok(Some(number)) => {
            let pull = load_pull(context, number)?.ok_or(crate::cells::Error::Invalid(
                "repository pull submission has no pull",
            ))?;
            return Ok(MutationResult::Success(CreatePullOutcome::Created(
                Box::new(pull),
            )));
        }
        Ok(None) => {}
        Err(crate::cells::Error::RequestConflict) => {
            return Ok(MutationResult::Rejected(CreatePullOutcome::RequestConflict));
        }
        Err(error) => return Err(error),
    }
    let comparison = Some(creation::Comparison {
        base_oid: input.base_oid.clone(),
        head_oid: input.head_oid.clone(),
    });
    // Creation is one Cell transaction. The committed index and the new
    // pull's projection advance together, so concurrent authors see one winner.
    let rejection = match rejection {
        Some(reason) => Some(reason),
        None => branch::open_for_comparison(
            context,
            &input.base_ref,
            &input.head_ref,
            input.head_repository,
        )?
        .map(creation::Failure::ExistingPull),
    };
    match input.metadata.resolve(
        context,
        SubjectKind::Pull,
        input.submission_id,
        digest,
        comparison,
        rejection,
    )? {
        creation::Resolution::Ready => {}
        creation::Resolution::Rejected(reason) => {
            return Ok(MutationResult::Success(
                CreatePullOutcome::MetadataRejected(reason),
            ));
        }
        creation::Resolution::Conflict => {
            return Ok(MutationResult::Rejected(CreatePullOutcome::RequestConflict));
        }
    }
    let milestone = input.metadata.selection.milestone;
    let sequence = context.sql(&SqlBatch { statements: vec![
            statement("UPDATE repository_sequences SET last = last + 1 WHERE kind = 'pull' AND last < 9007199254740991", vec![]),
            statement("SELECT last FROM repository_sequences WHERE kind = 'pull'", vec![]),
        ] })?;
    if sequence[0].rows_affected != 1 {
        return Err(crate::cells::Error::Invalid(
            "repository pull numbering is exhausted",
        ));
    }
    let now = timestamp(context.now_ms())?;
    let record = PullRecord {
        draft: input.draft,
        number: result_u64(&sequence, 1, 0)?,
        create_submission_id: input.submission_id,
        author: input.author,
        title: input.title,
        body: input.body,
        state: PullState::Open,
        base_ref: input.base_ref,
        base_oid: input.base_oid,
        retargeted_base: None,
        head_ref: input.head_ref,
        head_repository: input.head_repository,
        head_oid: input.head_oid,
        label_ids: input.metadata.selection.label_ids,
        assignees: input.metadata.eligible,
        merge_pending: None,
        merge: None,
        review_decisions: vec![],
        version: 1,
        created_at_ms: now,
        updated_at_ms: now,
    };
    insert(context, &record, digest.as_bytes())?;
    advance_revision(context)?;
    let target = Target::Pull {
        number: record.number,
    };
    let source = activity::append(context, target, &record.author, Action::Created)?;
    collaboration::links::branches::promotion::create(context, &record)?;
    cross::record(context, &record, cross_links)?;
    collaboration::links::keywords::projection::changed(context, record.number, "", &record.body)?;
    actions::changed(
        context,
        &record,
        Activity::Opened,
        &record.base_oid,
        &record.head_oid,
    )?;
    webhooks::pull(context, &record, webhooks::PullAction::Opened)?;
    crate::cells::repository::collaboration::body_written(context, &source, None, &record.body)?;
    collaboration::mentions::assigned(context, &source, &[], &record.assignees)?;
    creation::assign_milestone(
        context,
        Subject {
            kind: SubjectKind::Pull,
            number: record.number,
        },
        &record.author,
        milestone,
    )?;
    if !record.draft {
        review_requests::automatic::apply(
            context,
            &record,
            &record.author,
            input.code_owner_requests,
        )?;
    }
    Ok(MutationResult::Success(CreatePullOutcome::Created(
        Box::new(record),
    )))
}

pub(in crate::cells::repository) fn insert(
    context: &Transaction<'_>,
    record: &PullRecord,
    digest: &[u8; 32],
) -> crate::cells::Result<()> {
    context.sql(&SqlBatch { statements: vec![
            statement("INSERT INTO repository_pull_submissions(request_id, payload_digest, pull_number) VALUES (?, ?, ?)", vec![SqlValue::Blob(record.create_submission_id.to_vec()), SqlValue::Blob(digest.to_vec()), integer(record.number)?]),
            insert_pull_statement(record)?,
        ] })?;
    if let Some(repository) = record.head_repository {
        store_head_repository(context, record.number, repository)?;
    }
    lifecycle::create(context, record.number)?;
    let state = if record.draft {
        PullReadiness::Draft
    } else {
        PullReadiness::Ready
    };
    readiness::store(context, record.number, state)?;
    Ok(())
}

pub(crate) struct UpdatePull;

impl Mutation for UpdatePull {
    const CLASS: &'static str = crate::cells::repository::CLASS;
    const ID: u32 = 17;
    type Input = UpdatePullInput;
    type Output = UpdatePullOutcome;

    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> crate::cells::Result<MutationResult<Self::Output>> {
        if settings::archived(context)? {
            return Ok(MutationResult::Rejected(UpdatePullOutcome::Archived));
        }
        lifecycle::ensure_ready(context)?;
        validate_number(input.number)?;
        validate_author(&input.actor)?;
        validate_number(input.version)?;
        if let Some(title) = &input.title {
            validate_title(title)?;
        }
        if let Some(body) = &input.body {
            validate_body(body, false)?;
        }
        if let Some(labels) = &input.label_ids {
            validate_label_ids(labels)?;
        }
        if let Some(assignees) = &input.assignees {
            assignments::validate(assignees)?;
        }
        let Some(mut pull) = load_pull(context, input.number)? else {
            return Ok(MutationResult::Rejected(UpdatePullOutcome::NotFound));
        };
        let was_state = pull.state;
        let content_changed = input
            .title
            .as_ref()
            .is_some_and(|value| value != &pull.title)
            || input.body.as_ref().is_some_and(|value| value != &pull.body);
        let was_closed = pull.state != PullState::Open;
        let edited = input
            .title
            .as_ref()
            .is_some_and(|value| value != &pull.title)
            || input.body.as_ref().is_some_and(|value| value != &pull.body)
            || input
                .label_ids
                .as_ref()
                .is_some_and(|value| value != &pull.label_ids)
            || input
                .assignees
                .as_ref()
                .is_some_and(|value| value != &pull.assignees);
        if pull.version != input.version {
            return Ok(MutationResult::Rejected(UpdatePullOutcome::Conflict));
        }
        if pull.merge_pending.is_some() {
            return Ok(MutationResult::Rejected(UpdatePullOutcome::MergePending));
        }
        let author = same_author(&pull.author, &input.actor);
        if (input.title.is_some() || input.body.is_some()) && !author
            || input.state.is_some() && !(author || input.can_triage)
            || (input.label_ids.is_some() || input.assignees.is_some()) && !input.can_triage
        {
            return Ok(MutationResult::Rejected(UpdatePullOutcome::Forbidden));
        }
        if input.state == Some(PullState::Merged)
            || pull.state == PullState::Merged && input.state.is_some()
        {
            return Ok(MutationResult::Rejected(UpdatePullOutcome::InvalidState));
        }
        if pull.state == PullState::Closed
            && input.state == Some(PullState::Open)
            && input.reopen_comparison.is_none()
        {
            return Ok(MutationResult::Rejected(
                UpdatePullOutcome::BranchesUnavailable,
            ));
        }
        if let Some(labels) = &input.label_ids {
            for label in labels {
                let found = context.sql(&SqlBatch { statements: vec![statement("SELECT 1 FROM repository_labels WHERE number = ? AND deleted_version IS NULL", vec![integer(*label)?])] })?;
                if found[0].rows.is_empty() {
                    return Ok(MutationResult::Rejected(UpdatePullOutcome::InvalidLabel));
                }
            }
        }
        if let Some(value) = input.title {
            pull.title = value;
        }
        let previous_labels = pull.label_ids.clone();
        let prior_assignees = pull.assignees.clone();
        let previous_body = input
            .body
            .map(|body| std::mem::replace(&mut pull.body, body));
        if let Some(value) = input.state {
            pull.state = value;
        }
        if let Some(value) = input.label_ids {
            pull.label_ids = value;
        }
        let previous_assignees = input
            .assignees
            .map(|value| std::mem::replace(&mut pull.assignees, value));
        pull.version = pull
            .version
            .checked_add(1)
            .filter(|value| *value < MAX_NUMBER)
            .ok_or(crate::cells::Error::Invalid(
                "repository pull version is exhausted",
            ))?;
        pull.updated_at_ms = timestamp(context.now_ms())?;
        update_pull_row(context, &pull, input.version)?;
        lifecycle::change(
            context,
            pull.number,
            was_state,
            pull.state,
            pull.updated_at_ms,
        )?;
        // Progress changes commit with close/reopen and merge completion.
        let subject = collaboration::Subject {
            kind: collaboration::SubjectKind::Pull,
            number: pull.number,
        };
        collaboration::milestones::state_changed(
            context,
            subject,
            was_closed,
            pull.state != PullState::Open,
        )?;
        advance_revision(context)?;
        let target = Target::Pull {
            number: pull.number,
        };
        if edited {
            let source = activity::append(context, target, &input.actor, Action::Updated)?;
            if let Some(previous) = previous_assignees {
                collaboration::mentions::assigned(context, &source, &previous, &pull.assignees)?;
            }
            if let Some(previous) = previous_body.as_deref() {
                collaboration::links::keywords::projection::changed(
                    context,
                    pull.number,
                    previous,
                    &pull.body,
                )?;
                crate::cells::repository::collaboration::body_written(
                    context,
                    &source,
                    Some(previous),
                    &pull.body,
                )?;
            }
        }
        webhooks::metadata(
            context,
            subject,
            (&previous_labels, &pull.label_ids),
            (&prior_assignees, &pull.assignees),
        )?;
        if was_closed != (pull.state != PullState::Open) {
            let action = if pull.state == PullState::Open {
                Action::Reopened
            } else {
                Action::Closed
            };
            activity::append(context, target, &input.actor, action)?;
            let event = if pull.state == PullState::Open {
                let tips = input
                    .reopen_comparison
                    .as_ref()
                    .ok_or(crate::cells::Error::RequestConflict)?;
                actions::changed(
                    context,
                    &pull,
                    Activity::Reopened,
                    &tips.base_oid,
                    &tips.head_oid,
                )?;
                webhooks::PullAction::Reopened
            } else {
                webhooks::PullAction::Closed
            };
            webhooks::pull(context, &pull, event)?;
        } else if content_changed {
            webhooks::pull(context, &pull, webhooks::PullAction::Edited)?;
        }
        Ok(MutationResult::Success(UpdatePullOutcome::Updated(
            Box::new(pull),
        )))
    }
}

pub(crate) struct GetPull;

impl Read for GetPull {
    const CLASS: &'static str = crate::cells::repository::CLASS;
    const ID: u32 = 15;
    type Input = u64;
    type Output = Option<PullRecord>;

    fn execute(
        context: &mut Transaction<'_>,
        number: Self::Input,
    ) -> crate::cells::Result<Self::Output> {
        validate_number(number)?;
        load_pull_query(context, number)
    }
}

fn submitted_pull(
    context: &Transaction<'_>,
    id: [u8; 16],
    digest: blake3::Hash,
) -> crate::cells::Result<Option<u64>> {
    let result = context.query(
        "SELECT payload_digest, pull_number FROM repository_pull_submissions WHERE request_id = ?",
        &[SqlValue::Blob(id.to_vec())],
    )?;
    let Some(row) = result.rows.first() else {
        return Ok(None);
    };
    if result_blob(row, 0)? != digest.as_bytes() {
        return Err(crate::cells::Error::RequestConflict);
    }
    Ok(Some(result_u64_from_row(row, 1)?))
}

// A status check cannot call CreatePull or RejectStalePullComparison. Both
// can decide a missing submission while the original request is in flight.
pub(crate) struct GetPullCreation;

impl Read for GetPullCreation {
    const CLASS: &'static str = crate::cells::repository::CLASS;
    const ID: u32 = 6206;
    type Input = CreatePullInput;
    type Output = Result<Option<u64>, creation::Failure>;

    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> crate::cells::Result<Self::Output> {
        lifecycle::ensure_ready(context)?;
        validate_create_pull(&input)?;
        input.metadata.selection.validate()?;
        let digest = create_pull_digest(&input);
        if let Some(number) = submitted_pull(context, input.submission_id, digest)? {
            return Ok(Ok(Some(number)));
        }
        match creation::prior_rejection(
            context,
            SubjectKind::Pull,
            input.submission_id,
            digest.to_hex().as_str(),
        )? {
            creation::Resolution::Ready => Ok(Ok(None)),
            creation::Resolution::Rejected(reason) => Ok(Err(reason)),
            creation::Resolution::Conflict => Err(crate::cells::Error::RequestConflict),
        }
    }
}

pub(crate) struct GetPullSubmission;

impl Read for GetPullSubmission {
    const CLASS: &'static str = crate::cells::repository::CLASS;
    const ID: u32 = 16;
    type Input = PullSubmissionKey;
    type Output = Option<crate::cells::repository::collaboration::creation::Comparison>;

    fn execute(
        context: &mut Transaction<'_>,
        key: Self::Input,
    ) -> crate::cells::Result<Self::Output> {
        if key.pull.is_some() {
            return Err(crate::cells::Error::Invalid(
                "repository pull submission scope is invalid",
            ));
        }
        let result = context.sql(&SqlBatch {
            statements: vec![statement(
                "SELECT pull_number FROM repository_pull_submissions WHERE request_id = ?",
                vec![SqlValue::Blob(key.submission_id.to_vec())],
            )],
        })?;
        let record = result[0]
            .rows
            .first()
            .map(|row| result_u64_from_row(row, 0))
            .transpose()?
            .map(|number| load_pull_query(context, number))
            .transpose()
            .map(Option::flatten)?;
        if let Some(record) = record {
            return Ok(Some(
                crate::cells::repository::collaboration::creation::Comparison {
                    base_oid: record.base_oid,
                    head_oid: record.head_oid,
                },
            ));
        }
        // A rejected creation also keeps its original tips so branch movement
        // cannot rebind an unknown response to a different comparison.
        crate::cells::repository::collaboration::creation::rejected_comparison(
            context,
            key.submission_id,
        )
    }
}

pub(crate) struct ListPulls;

impl Read for ListPulls {
    const CLASS: &'static str = crate::cells::repository::CLASS;
    const ID: u32 = 17;
    type Input = SearchInput;
    type Output = search::index::Page<PullSummary>;

    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> crate::cells::Result<Self::Output> {
        search::index::page(
            context,
            input,
            Some(collaboration::SubjectKind::Pull),
            |_, _| Ok(()),
            |context, (), subject, metrics| PullSummary::load(context, subject.number, metrics),
        )
    }
}

impl PullSummary {
    pub(in crate::cells::repository) fn load(
        context: &Transaction<'_>,
        number: u64,
        metrics: search::index::Metrics,
    ) -> crate::cells::Result<Self> {
        let result = context.sql(&SqlBatch { statements: vec![statement("SELECT number, author_issuer, author_subject, author_name, title, state, base_ref, head_ref, label_ids, assignees, version, created_at_ms, updated_at_ms FROM repository_pulls WHERE number = ?", vec![integer(number)?])] })?;
        let row = result[0].rows.first().ok_or(crate::cells::Error::Invalid(
            "indexed pull request is missing",
        ))?;
        let state = PullState::from_code(result_u64_from_row(row, 5)?)?;
        let lifecycle = lifecycle::get(context, number, state)?;
        Ok(PullSummary {
            number: result_u64_from_row(row, 0)?,
            author: author_from_row(row, 1)?,
            title: result_text(row, 4)?,
            state,
            closed_at_ms: lifecycle.closed_at_ms,
            merged_at_ms: lifecycle.merged_at_ms,
            base_ref: result_text(row, 6)?,
            head_ref: result_text(row, 7)?,
            head_repository: head_repository(context, number)?,
            label_ids: decode_label_ids(result_blob(row, 8)?)?,
            assignees: assignments::decode(result_blob(row, 9)?)?,
            version: result_u64_from_row(row, 10)?,
            created_at_ms: result_u64_from_row(row, 11)?,
            updated_at_ms: result_u64_from_row(row, 12)?,
            draft: readiness::load(context, number)? == PullReadiness::Draft,
            comment_count: metrics.comments,
            reaction_count: metrics.reactions,
        })
    }
}

fn validate_create_pull(input: &CreatePullInput) -> crate::cells::Result<()> {
    validate_author(&input.author)?;
    validate_title(&input.title)?;
    validate_body(&input.body, false)?;
    validate_ref(&input.base_ref)?;
    validate_ref(&input.head_ref)?;
    validate_oid(&input.base_oid)?;
    validate_oid(&input.head_oid)?;
    if input
        .head_repository
        .is_some_and(|repository| repository.is_nil())
        || (input.head_repository.is_none() && input.base_ref == input.head_ref)
        || input.base_oid == input.head_oid
    {
        return Err(crate::cells::Error::Invalid(
            "repository pull branches are invalid",
        ));
    }
    Ok(())
}

pub(in crate::cells::repository) fn validate_ref(value: &str) -> crate::cells::Result<()> {
    if !value.starts_with("refs/heads/")
        || value == "refs/heads/"
        || value.len() > 1_024
        || value.chars().any(char::is_control)
    {
        return Err(crate::cells::Error::Invalid(
            "repository pull ref is invalid",
        ));
    }
    Ok(())
}

pub(in crate::cells::repository) fn validate_oid(value: &str) -> crate::cells::Result<()> {
    if value.len() != 40
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        || value.bytes().all(|byte| byte == b'0')
    {
        return Err(crate::cells::Error::Invalid(
            "repository pull object ID is invalid",
        ));
    }
    Ok(())
}

fn create_pull_digest(input: &CreatePullInput) -> blake3::Hash {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"crab.repository.pull-submission.v1\0");
    hash_text(&mut hasher, &input.author.issuer);
    hash_text(&mut hasher, &input.author.subject);
    for value in [
        &input.title,
        &input.body,
        &input.base_ref,
        &input.base_oid,
        &input.head_ref,
        &input.head_oid,
    ] {
        hash_text(&mut hasher, value);
    }
    // A default-ready request retains its durable submission identity.
    // Draft adds a tagged contribution so reusing an ID for another mode conflicts.
    if input.draft {
        hasher.update(b"draft\0");
    }
    if let Some(repository) = input.head_repository {
        hasher.update(b"head-repository\0");
        hasher.update(repository.as_bytes());
    }
    input.metadata.selection.hash(&mut hasher);
    // Derived code owners are evaluated at admission. Recovery retains the
    // already committed requests when grants or team membership change.
    hasher.finalize()
}
