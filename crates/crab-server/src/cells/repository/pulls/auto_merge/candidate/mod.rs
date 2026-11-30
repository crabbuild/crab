use super::*;
use crate::{
    auth::ActorAuthority,
    cells::{Error, Result},
};

pub(in crate::cells::repository) const FRESH: &str =
    "collaboration/v2/merge-queue-candidate-fresh/";
pub(in crate::cells::repository) const PINS: &str = "collaboration/v2/merge-queue-candidate-pins/";

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Intent {
    pub placement_generation: u64,
    pub request: Uuid,
    pub version: u64,
    pub base: String,
    pub head: String,
    pub previous: Option<String>,
    pub method: MergeMethod,
    pub order_revision: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Input {
    pub pull: u64,
    pub job: Uuid,
    pub intent: Intent,
    pub plan: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Fresh {
    format: u32,
    repository: Uuid,
    job: Job,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Pin {
    format: u32,
    repository: Uuid,
    capture: String,
    intent: Intent,
    plan: String,
}

fn location(prefix: &str, job: &Job) -> Result<String> {
    let attempt = job
        .queue
        .as_ref()
        .and_then(|queue| queue.testing.as_ref())
        .ok_or(Error::Invalid("Merge queue candidate has no captured test"))?;
    Ok(format!("{prefix}{}/{}", job.id, attempt.request_id))
}

fn digest(value: &impl Serialize) -> Result<String> {
    let bytes = serde_json::to_vec(value)?;
    Ok(blake3::hash(&bytes).to_hex().to_string())
}

fn validate_fresh(repository: Uuid, key: &str, value: &Fresh) -> Result<()> {
    let job = &value.job;
    if value.format != 2 || value.repository != repository || key != location(FRESH, job)? {
        return Err(Error::Invalid(
            "Merge queue candidate freshness does not match its exact location",
        ));
    }
    validate_author(&job.actor)?;
    super::super::operations::validate_ref(&job.base_ref)?;
    super::super::operations::validate_ref(&job.head_ref)?;
    let test = job
        .queue
        .as_ref()
        .and_then(|queue| queue.testing.as_ref())
        .ok_or(Error::Invalid(
            "Canonical queue freshness has no captured test",
        ))?;
    validate_number(job.pull)?;
    validate_number(job.initial_version)?;
    validate_number(test.version)?;
    validate_oid(&job.initial_base_oid)?;
    validate_oid(&job.head_oid)?;
    validate_oid(&test.base_oid)?;
    if let Some(previous) = &test.previous_oid {
        validate_oid(previous)?;
    }
    if repository.is_nil()
        || job.account.is_nil()
        || job.id.is_nil()
        || job.tracked_head.is_some()
        || test.request_id.get_version_num() != 7
        || test.order_revision > MAX_NUMBER
        || !job.method.supports_queue()
    {
        return Err(Error::Invalid("Canonical queue capture is invalid"));
    }
    Ok(())
}

fn same_capture(saved: &Job, current: &Job) -> bool {
    // Queue position and priority can change independently of the immutable
    // test recipe. The next attempt pins the new order revision separately.
    saved.pull == current.pull
        && saved.id == current.id
        && saved.account == current.account
        && saved.actor == current.actor
        && saved.base_ref == current.base_ref
        && saved.head_ref == current.head_ref
        && saved.head_repository == current.head_repository
        && saved.head_oid == current.head_oid
        && saved.tracked_head == current.tracked_head
        && saved.initial_base_oid == current.initial_base_oid
        && saved.initial_version == current.initial_version
        && saved.generation == current.generation
        && saved.queue_method_revision == current.queue_method_revision
        && saved.comparison_revision == current.comparison_revision
        && saved.method == current.method
        && saved.message == current.message
        && saved.when_ready == current.when_ready
        && saved
            .queue
            .as_ref()
            .and_then(|queue| queue.testing.as_ref())
            == current
                .queue
                .as_ref()
                .and_then(|queue| queue.testing.as_ref())
}

fn decode_fresh(raw: serde_json::Value) -> Result<Fresh> {
    let value: Fresh = serde_json::from_value(raw.clone())?;
    if serde_json::to_value(&value)? != raw {
        return Err(Error::Invalid(
            "Canonical queue capture has an unsupported nested shape",
        ));
    }
    Ok(value)
}

fn stored_fresh(context: &Transaction<'_>, key: &str) -> Result<Option<Fresh>> {
    context
        .document::<serde_json::Value>(key)?
        .map(decode_fresh)
        .transpose()
}

fn fresh(context: &Transaction<'_>, job: &Job) -> Result<Option<Fresh>> {
    let key = location(FRESH, job)?;
    let value = stored_fresh(context, &key)?;
    if let Some(value) = &value {
        validate_fresh(actors::repository(context)?, &key, value)?;
        if !same_capture(&value.job, job) {
            return Err(Error::Invalid(
                "Merge queue candidate freshness does not match its exact job",
            ));
        }
    }
    Ok(value)
}

pub(super) fn permits_test(context: &Transaction<'_>, job: &Job) -> Result<bool> {
    if job
        .queue
        .as_ref()
        .and_then(|queue| queue.testing.as_ref())
        .is_none()
    {
        return Ok(true);
    }
    Ok(fresh(context, job)?.is_some())
}

pub(super) fn capture(context: &Transaction<'_>, job: &Job) -> Result<()> {
    let value = Fresh {
        format: 2,
        repository: actors::repository(context)?,
        job: job.clone(),
    };
    let key = location(FRESH, job)?;
    match stored_fresh(context, &key)? {
        Some(existing) if existing == value => Ok(()),
        Some(_) => Err(Error::Invalid(
            "Merge queue candidate request is already reserved",
        )),
        None => context.put_document(&key, &value),
    }
}

pub(crate) fn plan_id(
    repository: Uuid,
    account: Uuid,
    pull: u64,
    job: Uuid,
    intent: &Intent,
) -> Result<String> {
    validate_number(pull)?;
    validate_number(intent.placement_generation)?;
    validate_number(intent.version)?;
    if intent.order_revision > MAX_NUMBER {
        return Err(Error::Invalid("Merge queue order revision is invalid"));
    }
    validate_oid(&intent.base)?;
    validate_oid(&intent.head)?;
    if let Some(previous) = &intent.previous {
        validate_oid(previous)?;
    }
    if repository.is_nil()
        || account.is_nil()
        || job.is_nil()
        || intent.request.get_version_num() != 7
        || !intent.method.supports_queue()
    {
        return Err(Error::Invalid(
            "Invalid canonical merge queue candidate intent",
        ));
    }
    let digest = crab_metadata::receipts::publication_request_digest(&(
        "merge_queue_candidate/authority-v2",
        repository,
        pull,
        job,
        ActorAuthority::Account { account },
        intent,
    ))
    .map_err(Error::sdk)?;
    Ok(
        blake3::Hash::from(crab_metadata::receipts::publication_plan_id(
            &digest,
            intent.request.as_bytes(),
        ))
        .to_hex()
        .to_string(),
    )
}

fn matches(job: &Job, intent: &Intent) -> bool {
    job.queue
        .as_ref()
        .and_then(|queue| queue.testing.as_ref())
        .is_some_and(|test| {
            test.request_id == intent.request
                && test.version == intent.version
                && test.base_oid == intent.base
                && test.previous_oid == intent.previous
                && test.order_revision == intent.order_revision
                && job.current_head_oid() == intent.head
                && job.method == intent.method
        })
}

pub(super) fn pin(context: &Transaction<'_>, input: Input) -> Result<MutationResult<Outcome>> {
    let Some(job) = context
        .document::<Job>(&key(ACTIVE, input.pull))?
        .filter(|job| job.id == input.job)
    else {
        return Ok(MutationResult::Rejected(Outcome::Changed));
    };
    let Some(capture) = fresh(context, &job)? else {
        return Ok(MutationResult::Rejected(
            Outcome::CandidateNeedsConfirmation,
        ));
    };
    let repository = actors::repository(context)?;
    if !matches(&job, &input.intent)
        || input.intent.order_revision != priority::revision(context, &job.base_ref)?
        || input.plan != plan_id(repository, job.account, job.pull, job.id, &input.intent)?
    {
        return Ok(MutationResult::Rejected(Outcome::Changed));
    }
    let pin = Pin {
        format: 2,
        repository,
        capture: digest(&capture)?,
        intent: input.intent,
        plan: input.plan,
    };
    let key = location(PINS, &job)?;
    match context.document::<Pin>(&key)? {
        Some(existing) if existing == pin => Ok(MutationResult::Success(Outcome::Saved)),
        Some(_) => Ok(MutationResult::Rejected(Outcome::Changed)),
        None => {
            context.put_document(&key, &pin)?;
            Ok(MutationResult::Success(Outcome::Saved))
        }
    }
}

pub(crate) struct PreparationAttempt {
    pub canonical: bool,
    pub source_digest: String,
}

pub(in crate::cells::repository) fn preparation_attempt(
    context: &Transaction<'_>,
    kind: worker_accounts::Kind,
    key: &str,
    raw: &serde_json::Value,
) -> Result<Option<PreparationAttempt>> {
    use worker_accounts::Kind;
    let (prefix, value) = match kind {
        Kind::ActiveMerge => (ACTIVE, raw),
        Kind::StoppedMerge => (
            STOPPED,
            raw.get("job")
                .ok_or(Error::Invalid("Stopped merge job is missing"))?,
        ),
        _ => return Ok(None),
    };
    let job: Job = serde_json::from_value(value.clone())?;
    if key != super::key(prefix, job.pull) {
        return Err(Error::Invalid(
            "Merge queue job key does not match its capture",
        ));
    }
    if job
        .queue
        .as_ref()
        .and_then(|queue| queue.testing.as_ref())
        .is_none()
    {
        return Ok(None);
    }
    let canonical = fresh(context, &job)?.is_some();
    Ok(Some(PreparationAttempt {
        canonical,
        source_digest: digest(&(actors::repository(context)?, key, raw))?,
    }))
}

pub(in crate::cells::repository) fn preparation_record(
    context: &Transaction<'_>,
    key: &str,
    raw: &serde_json::Value,
) -> Result<(Uuid, RepositoryAuthor)> {
    let repository = actors::repository(context)?;
    let value = if key.starts_with(FRESH) {
        let value = decode_fresh(raw.clone())?;
        validate_fresh(repository, key, &value)?;
        value
    } else if let Some(suffix) = key.strip_prefix(PINS) {
        let pin: Pin = serde_json::from_value(raw.clone())?;
        let freshkey = format!("{FRESH}{suffix}");
        let value = stored_fresh(context, &freshkey)?.ok_or(Error::Invalid(
            "Queue candidate pin has no exact fresh capture",
        ))?;
        validate_fresh(repository, &freshkey, &value)?;
        if pin.format != 2
            || pin.repository != repository
            || pin.capture != digest(&value)?
            || !matches(&value.job, &pin.intent)
            || pin.plan
                != plan_id(
                    repository,
                    value.job.account,
                    value.job.pull,
                    value.job.id,
                    &pin.intent,
                )?
        {
            return Err(Error::Invalid(
                "Canonical queue pin source does not match its exact capture",
            ));
        }
        value
    } else {
        return Err(Error::Invalid(
            "Unknown canonical queue candidate source prefix",
        ));
    };
    validate_number(value.job.pull)?;
    validate_author(&value.job.actor)?;
    if value.job.account.is_nil() || value.job.id.is_nil() {
        return Err(Error::Invalid(
            "Canonical queue capture has no account authority",
        ));
    }
    Ok((value.job.account, value.job.actor))
}

#[cfg(test)]
mod tests;
