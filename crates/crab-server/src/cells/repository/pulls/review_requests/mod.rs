use super::*;
use crate::cells::repository::collaboration::{
    Target,
    activity::{self, Action},
};

pub(crate) mod automatic;
pub(crate) mod routing;
pub(crate) mod teams;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum State {
    Requested,
    Cancelled,
    Fulfilled { review: u64 },
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    pub id: String,
    pub reviewer: RepositoryActor,
    pub requested_by: RepositoryActor,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub code_owner: bool,
    pub state: State,
    pub requested_at: u64,
    pub updated_at: u64,
}

fn prefix(pull: u64) -> String {
    format!("collaboration/v1/pulls/{pull:016x}/review-requests/")
}

fn address(pull: u64, reviewer: &RepositoryActor) -> crate::cells::Result<actors::ActorAddress> {
    actors::validate(reviewer)?;
    if reviewer.authority.account().is_none() {
        return Err(crate::cells::Error::Invalid(
            "Review recipients must be accounts",
        ));
    }
    Ok(actors::ActorAddress::PrivateOwner {
        family: actors::PrivateFamily::ReviewRequest,
        scope: actors::PrivateScope::Pull { pull },
        owner: reviewer.authority,
    })
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredRequest {
    reviewer: RepositoryAuthor,
    requested_by: RepositoryAuthor,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    code_owner: bool,
    state: State,
    requested_at: u64,
    updated_at: u64,
}

fn requester(pull: u64, recipient_key: &str) -> actors::AttributionTarget {
    actors::AttributionTarget::ReviewRequester {
        pull,
        recipient_key: recipient_key.to_owned(),
    }
}

pub(super) fn load_owner(
    context: &Transaction<'_>,
    pull: u64,
    reviewer: &RepositoryActor,
) -> crate::cells::Result<Option<Request>> {
    let Some(location) = actors::load_location(context, &address(pull, reviewer)?)? else {
        return Ok(None);
    };
    let id = location
        .strip_prefix(&prefix(pull))
        .ok_or(crate::cells::Error::SchemaUnavailable)?;
    load(context, pull, id)
}

fn validate_id(id: &str) -> crate::cells::Result<()> {
    if id.len() != 64
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(crate::cells::Error::Invalid("review request ID is invalid"));
    }
    Ok(())
}

fn validate(request: &Request) -> crate::cells::Result<()> {
    actors::validate(&request.reviewer)?;
    actors::validate(&request.requested_by)?;
    validate_id(&request.id)?;
    if request.reviewer.authority.account().is_none() {
        return Err(crate::cells::Error::Invalid(
            "Review recipients must be accounts",
        ));
    }
    if let State::Fulfilled { review } = request.state {
        validate_number(review)?;
    }
    Ok(())
}

pub(super) fn load(
    context: &Transaction<'_>,
    pull: u64,
    id: &str,
) -> crate::cells::Result<Option<Request>> {
    validate_number(pull)?;
    validate_id(id)?;
    let location = format!("{}{id}", prefix(pull));
    let Some(raw) = context.document::<StoredRequest>(&location)? else {
        return Ok(None);
    };
    let actors::ActorAddress::PrivateOwner {
        family: actors::PrivateFamily::ReviewRequest,
        scope: actors::PrivateScope::Pull { pull: actual_pull },
        owner,
    } = actors::owner_at_location(context, &location)?
    else {
        return Err(crate::cells::Error::SchemaUnavailable);
    };
    if actual_pull != pull {
        return Err(crate::cells::Error::SchemaUnavailable);
    }
    owner
        .account()
        .ok_or(crate::cells::Error::SchemaUnavailable)?;
    let requested_by = actors::load(
        context,
        &actors::ActorAddress::Attribution {
            target: requester(pull, id),
        },
        &raw.requested_by,
    )?;
    let request = Request {
        id: id.to_owned(),
        reviewer: RepositoryActor {
            authority: owner,
            attribution: raw.reviewer,
        },
        requested_by,
        code_owner: raw.code_owner,
        state: raw.state,
        requested_at: raw.requested_at,
        updated_at: raw.updated_at,
    };
    validate(&request)?;
    Ok(Some(request))
}

fn store(context: &Transaction<'_>, pull: u64, request: &Request) -> crate::cells::Result<()> {
    validate(request)?;
    let location = actors::allocate_location(context, &address(pull, &request.reviewer)?)?;
    if location != format!("{}{}", prefix(pull), request.id) {
        return Err(crate::cells::Error::SchemaUnavailable);
    }
    let target = requester(pull, &request.id);
    if context.document::<StoredRequest>(&location)?.is_some() {
        actors::replace_attribution(context, target, Some(&request.requested_by))?;
    } else {
        actors::bind(
            context,
            &actors::ActorAddress::Attribution { target },
            &request.requested_by,
        )?;
    }
    context.put_document(
        &location,
        &StoredRequest {
            reviewer: request.reviewer.attribution.clone(),
            requested_by: request.requested_by.attribution.clone(),
            code_owner: request.code_owner,
            state: request.state.clone(),
            requested_at: request.requested_at,
            updated_at: request.updated_at,
        },
    )
}

fn project(context: &Transaction<'_>, pull: u64, request: &Request) -> crate::cells::Result<()> {
    store(context, pull, request)?;
    super::super::search::reviews::requested(
        context,
        pull,
        &request.reviewer,
        request.state == State::Requested,
        &request.id,
    )
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Selection {
    pub pull: u64,
    pub version: u64,
    pub actor: RepositoryActor,
    pub can_manage: bool,
    pub reviewer: RepositoryActor,
    pub requested: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) enum Outcome {
    Applied(Box<Request>),
    Archived,
    NotFound,
    Forbidden,
    OwnReview,
    Closed,
    MergePending,
    Conflict,
}

pub(crate) struct SetReviewRequest;
impl Mutation for SetReviewRequest {
    const CLASS: &'static str = crate::cells::repository::CLASS;
    const ID: u32 = 250;
    type Input = Selection;
    type Output = Outcome;

    fn execute(
        context: &mut Transaction<'_>,
        input: Selection,
    ) -> crate::cells::Result<MutationResult<Outcome>> {
        if settings::archived(context)? {
            return Ok(MutationResult::Rejected(Outcome::Archived));
        }
        validate_number(input.pull)?;
        validate_number(input.version)?;
        actors::ensure_ready(context)?;
        actors::validate(&input.actor)?;
        actors::validate(&input.reviewer)?;
        let Some(mut pull) = load_pull(context, input.pull)? else {
            return Ok(MutationResult::Rejected(Outcome::NotFound));
        };
        if !input.can_manage {
            return Ok(MutationResult::Rejected(Outcome::Forbidden));
        }
        if same_author(&input.reviewer, &pull.author) {
            return Ok(MutationResult::Rejected(Outcome::OwnReview));
        }
        if pull.state != PullState::Open {
            return Ok(MutationResult::Rejected(Outcome::Closed));
        }
        if pull.merge_pending.is_some() {
            return Ok(MutationResult::Rejected(Outcome::MergePending));
        }
        let existing = load_owner(context, pull.number, &input.reviewer)?;
        if let Some(request) = &existing {
            if (request.state == State::Requested) == input.requested {
                return Ok(MutationResult::Success(Outcome::Applied(Box::new(
                    request.clone(),
                ))));
            }
        } else if !input.requested {
            return Ok(MutationResult::Rejected(Outcome::NotFound));
        }
        if pull.version != input.version {
            return Ok(MutationResult::Rejected(Outcome::Conflict));
        }
        let now = timestamp(context.now_ms())?;
        let request = if input.requested {
            Request {
                id: match existing.as_ref() {
                    Some(request) => request.id.clone(),
                    None => blake3::Hash::from_bytes(actors::identity(input.reviewer.authority)?)
                        .to_hex()
                        .to_string(),
                },
                reviewer: input.reviewer,
                requested_by: input.actor.clone(),
                code_owner: false,
                state: State::Requested,
                requested_at: now,
                updated_at: now,
            }
        } else {
            let Some(mut request) = existing else {
                return Ok(MutationResult::Rejected(Outcome::NotFound));
            };
            request.state = State::Cancelled;
            request.updated_at = now;
            request
        };
        super::super::search::index::ensure_ready(context)?;
        project(context, pull.number, &request)?;
        let old_version = pull.version;
        pull.version = next_version(pull.version)?;
        pull.updated_at_ms = now;
        update_pull_row(context, &pull, old_version)?;
        let action = if input.requested {
            Action::ReviewRequested {
                reviewer: request.reviewer.attribution.name.clone(),
            }
        } else {
            Action::ReviewRequestCancelled {
                reviewer: request.reviewer.attribution.name.clone(),
            }
        };
        let event = activity::append(
            context,
            Target::Pull {
                number: pull.number,
            },
            &input.actor,
            action,
        )?;
        if input.requested {
            super::super::collaboration::mentions::review_requested(
                context,
                &event,
                request.reviewer.authority.account(),
            )?;
        }
        advance_revision(context)?;
        Ok(MutationResult::Success(Outcome::Applied(Box::new(request))))
    }
}

// Called only for a newly created review, after submission replay is resolved.
// Keeping this inside review creation prevents a retry fulfilling a newer request.
pub(super) fn fulfill(
    context: &Transaction<'_>,
    review: &PullReviewRecord,
) -> crate::cells::Result<bool> {
    // Invitations belong only to human accounts. Local and service reviews
    // remain valid contributions but cannot fulfill an account's invitation.
    if review.author.authority.account().is_none() {
        return Ok(false);
    }
    let Some(mut request) = load_owner(context, review.pull, &review.author)? else {
        return Ok(false);
    };
    if request.state != State::Requested {
        return Ok(false);
    }
    request.state = State::Fulfilled {
        review: review.number,
    };
    request.updated_at = review.created_at_ms;
    store(context, review.pull, &request)?;
    Ok(true)
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Key {
    pub pull: u64,
    pub id: String,
}

pub(crate) struct GetReviewRequest;
impl Read for GetReviewRequest {
    const CLASS: &'static str = crate::cells::repository::CLASS;
    const ID: u32 = 250;
    type Input = Key;
    type Output = Option<Request>;
    fn execute(context: &mut Transaction<'_>, key: Key) -> crate::cells::Result<Self::Output> {
        load(context, key.pull, &key.id)
    }
}

pub(in crate::cells::repository) struct IndexPage {
    pub items: Vec<(u64, Request)>,
    pub next: Option<String>,
}

// Rebuild advances over at most eight source documents, including unrelated
// pull metadata. Filtering before advancing could turn sparse requests into an
// unbounded walk. The original qualified request remains canonical.
pub(in crate::cells::repository) fn index_page(
    context: &Transaction<'_>,
    before: Option<&str>,
) -> crate::cells::Result<IndexPage> {
    let prefix = "collaboration/v1/pulls/";
    if before.is_some_and(|key| !key.starts_with(prefix)) {
        return Err(crate::cells::Error::Invalid(
            "Review request source cursor is invalid",
        ));
    }
    let rows = context.documents::<serde_json::Value>(prefix, before, 8)?;
    let next = (rows.len() == 8)
        .then(|| rows.last().map(|(key, _)| key.clone()))
        .flatten();
    let mut requests = Vec::new();
    for (key, value) in rows {
        let Some((pull, rest)) = key.strip_prefix(prefix).and_then(|key| key.split_once('/'))
        else {
            continue;
        };
        let Some(id) = rest.strip_prefix("review-requests/") else {
            continue;
        };
        let pull = u64::from_str_radix(pull, 16).map_err(crate::cells::Error::sdk)?;
        validate_number(pull)?;
        let _: StoredRequest = serde_json::from_value(value)?;
        let request = load(context, pull, id)?.ok_or(crate::cells::Error::SchemaUnavailable)?;
        requests.push((pull, request));
    }
    Ok(IndexPage {
        items: requests,
        next,
    })
}

#[cfg(test)]
pub(crate) mod tests;
