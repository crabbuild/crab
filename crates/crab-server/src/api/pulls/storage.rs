use crate::cells::repository::RepositoryActor;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    app::{self, Error, Result},
    cells::repository::{
        CaptureMergeEffects, CaptureMergeEffectsInput, CreatePull, CreatePullComment,
        CreatePullCommentInput, CreatePullCommentOutcome, CreatePullInput, CreatePullOutcome,
        CreatePullReview, CreatePullReviewInput, CreatePullReviewOutcome, CreatePullWithLinks,
        GetPull, GetPullComment, GetPullMergeSubmission, GetPullReviewSubmission,
        GetPullSubmission, ListPullComments, PullChildKey, PullChildListInput, PullMergeTransition,
        PullRecord, PullSubmissionKey, RejectStalePullComparison, ReservePullMerge,
        ReservePullMergeInput, ReservePullMergeOutcome, ReviewComparison, TransitionPullMerge,
        TransitionPullMergeInput, TransitionPullMergeOutcome, UpdatePull, UpdatePullComment,
        UpdatePullCommentInput, UpdatePullCommentOutcome, UpdatePullInput, UpdatePullOutcome,
        UpdatePullReview, UpdatePullReviewInput, UpdatePullReviewOutcome,
        collaboration::links::branches::promotion::cross,
    },
    repository::Repository,
    server::Server,
};

pub(super) use crate::cells::repository::{MergeMethod, PullState, ReviewState};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PullMerge {
    pub request_id: String,
    pub author: RepositoryActor,
    pub method: MergeMethod,
    pub pull_version: u64,
    pub base_oid: String,
    pub head_oid: String,
    pub commit_oid: String,
    pub message: String,
    pub created_at: u64,
    pub publication_plan: Option<String>,
    #[serde(default)]
    pub tested_candidate: bool,
    pub bypass_rulesets: Vec<crate::cells::repository::rulesets::RulesetId>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PullReviewDecision {
    pub review: u64,
    pub author: RepositoryActor,
    pub state: ReviewState,
    pub commit_oid: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comparison: Option<ReviewComparison>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PullRequest {
    pub draft: bool,
    pub number: u64,
    pub request_id: String,
    pub author: RepositoryActor,
    pub title: String,
    pub body: String,
    pub state: PullState,
    pub base_ref: String,
    pub base_oid: String,
    pub head_ref: String,
    pub head_repository: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retargeted_base: Option<crate::cells::repository::pull_base::Snapshot>,
    pub head_oid: String,
    pub label_ids: Vec<u64>,
    pub assignees: Vec<crate::cells::repository::assignments::Assignee>,
    pub merge_pending: Option<PullMerge>,
    pub merge: Option<PullMerge>,
    pub review_decisions: Vec<PullReviewDecision>,
    pub version: u64,
    pub created_at: u64,
    pub updated_at: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::api) struct PullComment {
    pub number: u64,
    pub author: RepositoryActor,
    pub body: String,
    pub version: u64,
    pub created_at: u64,
    pub updated_at: u64,
}

pub(super) struct NewPullRequest {
    pub metadata: crate::cells::repository::collaboration::creation::Input,
    pub code_owner_requests: crate::cells::repository::review_requests::automatic::Plan,
    pub draft: bool,
    pub author: RepositoryActor,
    pub request_id: String,
    pub title: String,
    pub body: String,
    pub base_ref: String,
    pub base_oid: String,
    pub head_ref: String,
    pub head_repository: Option<Uuid>,
    pub head_oid: String,
}

pub(super) struct PullEdit {
    pub actor: RepositoryActor,
    pub can_triage: bool,
    pub version: u64,
    pub title: Option<String>,
    pub body: Option<String>,
    pub state: Option<PullState>,
    pub label_ids: Option<Vec<u64>>,
    pub assignees: Option<Vec<crate::cells::repository::assignments::Assignee>>,
}

pub(super) struct NewPullReview {
    pub author: RepositoryActor,
    pub request_id: String,
    pub body: String,
    pub state: ReviewState,
    pub commit_oid: String,
    pub comparison: Option<ReviewComparison>,
    pub base_revision: Option<u64>,
}

impl PullRequest {
    pub(super) fn comparison_snapshot(&self) -> (&str, &str) {
        self.retargeted_base
            .as_ref()
            .map_or((&self.base_oid, &self.head_oid), |base| {
                (&base.base_oid, &base.head_oid)
            })
    }
}

pub(super) struct NewPullMerge {
    pub author: RepositoryActor,
    pub request_id: String,
    pub method: MergeMethod,
    pub tested_candidate_oid: Option<String>,
    pub pull_version: u64,
    pub base_oid: String,
    pub head_oid: String,
    pub message: String,
    pub bypass_rulesets: Vec<crate::cells::repository::rulesets::RulesetId>,
}

pub(super) struct PullDetail {
    pub pull: PullRequest,
    pub lifecycle: crate::cells::repository::PullLifecycle,
}
pub(super) async fn detail(
    server: &Server,
    repo: &Repository,
    number: u64,
) -> Result<Option<PullDetail>> {
    let routed = crate::app::repository_cell(server, repo)?;
    let detail = crate::app::query_output(
        routed
            .client
            .query::<crate::cells::repository::GetPullDetail>(&routed.target, None, number)
            .await,
    )?;
    Ok(detail.map(|value| PullDetail {
        pull: from_pull(value.pull),
        lifecycle: value.lifecycle,
    }))
}

pub(super) async fn pull(
    server: &Server,
    repo: &Repository,
    number: u64,
) -> Result<Option<PullRequest>> {
    let routed = crate::app::repository_cell(server, repo)?;
    crate::app::query_output(
        routed
            .client
            .query::<GetPull>(&routed.target, None, number)
            .await,
    )
    .map(|pull| pull.map(from_pull))
}

pub(super) async fn pull_submission(
    server: &Server,
    repo: &Repository,
    request_id: &str,
) -> Result<Option<crate::cells::repository::collaboration::creation::Comparison>> {
    let routed = crate::app::repository_cell(server, repo)?;
    crate::app::query_output(
        routed
            .client
            .query::<GetPullSubmission>(
                &routed.target,
                None,
                PullSubmissionKey {
                    pull: None,
                    submission_id: submission_id(request_id)?,
                },
            )
            .await,
    )
}

pub(super) async fn create_pull(
    server: &Server,
    repo: &Repository,
    input: NewPullRequest,
    stale: bool,
    links: Option<cross::Batch>,
) -> Result<PullRequest> {
    let routed = app::repository_cell(server, repo)?;
    let input = CreatePullInput {
        metadata: input.metadata,
        code_owner_requests: input.code_owner_requests,
        draft: input.draft,
        submission_id: submission_id(&input.request_id)?,
        author: input.author.clone(),
        title: input.title,
        body: input.body,
        base_ref: input.base_ref,
        base_oid: input.base_oid,
        head_ref: input.head_ref,
        head_repository: input.head_repository,
        head_oid: input.head_oid,
    };
    let identity = crate::app::mutation_identity()?;
    let result = if stale {
        routed
            .client
            .command::<RejectStalePullComparison>(&routed.target, identity, input)
            .await
    } else if let Some(links) = links {
        routed
            .client
            .command::<CreatePullWithLinks>(&routed.target, identity, (input, links))
            .await
    } else {
        routed
            .client
            .command::<CreatePull>(&routed.target, identity, input)
            .await
    };
    match crate::app::command_output(result)? {
        CreatePullOutcome::MetadataRejected(reason) => Err(Error::CreationRejected(reason)),
        CreatePullOutcome::Archived => Err(Error::Archived),
        CreatePullOutcome::Created(pull) => Ok(from_pull(*pull)),
        CreatePullOutcome::RequestConflict => Err(Error::RequestConflict),
    }
}

pub(super) async fn update_pull(
    server: &Server,
    repo: &Repository,
    number: u64,
    input: PullEdit,
    reopen_available: bool,
) -> Result<PullRequest> {
    let routed = app::repository_cell(server, repo)?;
    match crate::app::command_output(
        routed
            .client
            .command::<UpdatePull>(
                &routed.target,
                crate::app::mutation_identity()?,
                UpdatePullInput {
                    number,
                    actor: input.actor.clone(),
                    can_triage: input.can_triage,
                    version: input.version,
                    title: input.title,
                    body: input.body,
                    state: input.state,
                    reopen_available,
                    label_ids: input.label_ids,
                    assignees: input.assignees,
                },
            )
            .await,
    )? {
        UpdatePullOutcome::Archived => Err(Error::Archived),
        UpdatePullOutcome::Updated(pull) => Ok(from_pull(*pull)),
        UpdatePullOutcome::NotFound => Err(Error::NotFound),
        UpdatePullOutcome::Forbidden => Err(Error::Forbidden),
        UpdatePullOutcome::MergePending => Err(Error::MergePending),
        UpdatePullOutcome::BranchesUnavailable => Err(Error::PullBranchesUnavailable),
        UpdatePullOutcome::InvalidState => {
            Err(Error::Invalid("Merged pull requests cannot change state"))
        }
        UpdatePullOutcome::InvalidLabel => Err(Error::Invalid(
            "Label selection contains an unknown or deleted label",
        )),
        UpdatePullOutcome::Conflict => Err(Error::Conflict),
    }
}

pub(super) async fn comments(
    server: &Server,
    repo: &Repository,
    pull: u64,
    before: Option<u64>,
    limit: u8,
) -> Result<Option<(Vec<PullComment>, Option<u64>)>> {
    let routed = crate::app::repository_cell(server, repo)?;
    let page = crate::app::query_output(
        routed
            .client
            .query::<ListPullComments>(
                &routed.target,
                None,
                PullChildListInput {
                    pull,
                    before,
                    limit,
                },
            )
            .await,
    )?;
    Ok(page.map(|page| {
        (
            page.items.into_iter().map(from_comment).collect(),
            page.next,
        )
    }))
}

pub(super) async fn comment(
    server: &Server,
    repo: &Repository,
    pull: u64,
    number: u64,
) -> Result<Option<PullComment>> {
    let routed = crate::app::repository_cell(server, repo)?;
    crate::app::query_output(
        routed
            .client
            .query::<GetPullComment>(&routed.target, None, PullChildKey { pull, number })
            .await,
    )
    .map(|value| value.map(from_comment))
}

pub(super) async fn create_comment(
    server: &Server,
    repo: &Repository,
    principal: &crate::auth::Principal,
    pull: u64,
    author: RepositoryActor,
    request_id: String,
    body: String,
) -> Result<PullComment> {
    let routed = app::repository_cell(server, repo)?;
    let can_write = app::membership(server, principal, repo)
        .await?
        .principal
        .can_write(repo.id);
    match crate::app::command_output(
        routed
            .client
            .command::<CreatePullComment>(
                &routed.target,
                crate::app::mutation_identity()?,
                CreatePullCommentInput {
                    can_post_locked: can_write,
                    can_mark_duplicate: can_write,
                    pull,
                    submission_id: submission_id(&request_id)?,
                    author: author.clone(),
                    body,
                },
            )
            .await,
    )? {
        CreatePullCommentOutcome::Archived => Err(Error::Archived),
        CreatePullCommentOutcome::Locked => Err(Error::ConversationLocked),
        CreatePullCommentOutcome::Created(comment) => Ok(from_comment(comment)),
        CreatePullCommentOutcome::PullNotFound => Err(Error::NotFound),
        CreatePullCommentOutcome::RequestConflict => Err(Error::RequestConflict),
    }
}

pub(super) async fn update_comment(
    server: &Server,
    repo: &Repository,
    principal: &crate::auth::Principal,
    pull: u64,
    number: u64,
    actor: RepositoryActor,
    version: u64,
    body: String,
) -> Result<PullComment> {
    let routed = app::repository_cell(server, repo)?;
    match crate::app::command_output(
        routed
            .client
            .command::<UpdatePullComment>(
                &routed.target,
                crate::app::mutation_identity()?,
                UpdatePullCommentInput {
                    can_post_locked: app::membership(server, principal, repo)
                        .await?
                        .principal
                        .can_write(repo.id),
                    key: PullChildKey { pull, number },
                    actor: actor.clone(),
                    version,
                    body,
                },
            )
            .await,
    )? {
        UpdatePullCommentOutcome::Archived => Err(Error::Archived),
        UpdatePullCommentOutcome::Locked => Err(Error::ConversationLocked),
        UpdatePullCommentOutcome::Updated(comment) => Ok(from_comment(comment)),
        UpdatePullCommentOutcome::NotFound => Err(Error::NotFound),
        UpdatePullCommentOutcome::Forbidden => Err(Error::Forbidden),
        UpdatePullCommentOutcome::Conflict => Err(Error::Conflict),
    }
}

pub(super) async fn reviews(
    server: &Server,
    repo: &Repository,
    pull: u64,
    before: Option<u64>,
    limit: u8,
) -> Result<
    Option<(
        Vec<crate::cells::repository::review_dismissals::Detail>,
        Option<u64>,
    )>,
> {
    let routed = crate::app::repository_cell(server, repo)?;
    let page = crate::app::query_output(
        routed
            .client
            .query::<crate::cells::repository::review_dismissals::ListReviewDetails>(
                &routed.target,
                None,
                PullChildListInput {
                    pull,
                    before,
                    limit,
                },
            )
            .await,
    )?;
    Ok(page.map(|page| (page.items, page.next)))
}

pub(super) async fn review(
    server: &Server,
    repo: &Repository,
    pull: u64,
    number: u64,
) -> Result<Option<crate::cells::repository::review_dismissals::Detail>> {
    let routed = crate::app::repository_cell(server, repo)?;
    crate::app::query_output(
        routed
            .client
            .query::<crate::cells::repository::review_dismissals::GetReviewDetail>(
                &routed.target,
                None,
                PullChildKey { pull, number },
            )
            .await,
    )
}

pub(super) async fn review_submission(
    server: &Server,
    repo: &Repository,
    pull: u64,
    request_id: &str,
) -> Result<Option<crate::cells::repository::PullReviewRecord>> {
    let routed = crate::app::repository_cell(server, repo)?;
    crate::app::query_output(
        routed
            .client
            .query::<GetPullReviewSubmission>(
                &routed.target,
                None,
                PullSubmissionKey {
                    pull: Some(pull),
                    submission_id: submission_id(request_id)?,
                },
            )
            .await,
    )
}

pub(super) async fn create_review(
    server: &Server,
    repo: &Repository,
    principal: &crate::auth::Principal,
    pull: u64,
    input: NewPullReview,
) -> Result<crate::cells::repository::PullReviewRecord> {
    let routed = app::repository_cell(server, repo)?;
    let membership = crate::app::membership(server, principal, repo).await?;
    let outcome = crate::app::command_output(
        routed
            .client
            .command::<CreatePullReview>(
                &routed.target,
                crate::app::mutation_identity()?,
                CreatePullReviewInput {
                    can_post_locked: membership.principal.can_write(repo.id),
                    review_teams: membership.review_teams,
                    pull,
                    submission_id: submission_id(&input.request_id)?,
                    author: input.author.clone(),
                    body: input.body,
                    state: input.state,
                    commit_oid: input.commit_oid,
                    comparison: input.comparison,
                    base_revision: input.base_revision,
                },
            )
            .await,
    )?;
    review_result(outcome)
}

pub(super) fn review_result(
    outcome: CreatePullReviewOutcome,
) -> Result<crate::cells::repository::PullReviewRecord> {
    match outcome {
        CreatePullReviewOutcome::Archived => Err(Error::Archived),
        CreatePullReviewOutcome::Locked => Err(Error::ConversationLocked),
        CreatePullReviewOutcome::Created(review) => Ok(*review),
        CreatePullReviewOutcome::PullNotFound => Err(Error::NotFound),
        CreatePullReviewOutcome::PullClosed => {
            Err(Error::Invalid("Closed pull requests cannot be reviewed"))
        }
        CreatePullReviewOutcome::MergePending => Err(Error::MergePending),
        CreatePullReviewOutcome::OwnReview => Err(Error::OwnReview),
        CreatePullReviewOutcome::DecisionLimit => Err(Error::Invalid(
            "Pull requests support at most 96 review decisions",
        )),
        CreatePullReviewOutcome::RequestConflict => Err(Error::RequestConflict),
        CreatePullReviewOutcome::ComparisonChanged => Err(Error::Conflict),
    }
}

pub(super) async fn update_review(
    server: &Server,
    repo: &Repository,
    principal: &crate::auth::Principal,
    pull: u64,
    number: u64,
    actor: RepositoryActor,
    version: u64,
    body: String,
) -> Result<crate::cells::repository::PullReviewRecord> {
    let routed = app::repository_cell(server, repo)?;
    match crate::app::command_output(
        routed
            .client
            .command::<UpdatePullReview>(
                &routed.target,
                crate::app::mutation_identity()?,
                UpdatePullReviewInput {
                    can_post_locked: app::membership(server, principal, repo)
                        .await?
                        .principal
                        .can_write(repo.id),
                    key: PullChildKey { pull, number },
                    actor: actor.clone(),
                    version,
                    body,
                },
            )
            .await,
    )? {
        UpdatePullReviewOutcome::Archived => Err(Error::Archived),
        UpdatePullReviewOutcome::Locked => Err(Error::ConversationLocked),
        UpdatePullReviewOutcome::Updated(review) => Ok(*review),
        UpdatePullReviewOutcome::NotFound => Err(Error::NotFound),
        UpdatePullReviewOutcome::Forbidden => Err(Error::Forbidden),
        UpdatePullReviewOutcome::Conflict => Err(Error::Conflict),
    }
}

pub(super) async fn recover_merge(
    server: &Server,
    repo: &Repository,
    input: &NewPullMerge,
    pull: u64,
) -> Result<Option<PullMerge>> {
    let routed = crate::app::repository_cell(server, repo)?;
    let merge = crate::app::query_output(
        routed
            .client
            .query::<GetPullMergeSubmission>(
                &routed.target,
                None,
                PullSubmissionKey {
                    pull: Some(pull),
                    submission_id: submission_id(&input.request_id)?,
                },
            )
            .await,
    )?;
    match merge {
        Some(record) if merge_matches_cell(&record, input) => Ok(Some(from_merge(record))),
        Some(_) => Err(Error::RequestConflict),
        None => Ok(None),
    }
}

pub(super) async fn reserve_merge(
    server: &Server,
    repo: &Repository,
    pull: u64,
    input: &NewPullMerge,
    commit_oid: gix_hash::ObjectId,
    created_at: u64,
    publication_plan: String,
) -> Result<PullMerge> {
    let merge = to_merge(input, commit_oid.to_string(), created_at, publication_plan)?;
    reserve_merge_record(server, repo, pull, merge)
        .await
        .map(from_merge)
}

async fn reserve_merge_record(
    server: &Server,
    repo: &Repository,
    pull: u64,
    merge: crate::cells::repository::PullMerge,
) -> Result<crate::cells::repository::PullMerge> {
    let routed = crate::app::repository_cell(server, repo)?;
    match crate::app::command_output(
        routed
            .client
            .command::<ReservePullMerge>(
                &routed.target,
                crate::app::mutation_identity()?,
                ReservePullMergeInput { pull, merge },
            )
            .await,
    )? {
        ReservePullMergeOutcome::Reserved(saved) => Ok(*saved),
        ReservePullMergeOutcome::Draft => Err(Error::DraftPull),
        ReservePullMergeOutcome::Archived => Err(Error::Archived),
        ReservePullMergeOutcome::PullNotFound => Err(Error::NotFound),
        ReservePullMergeOutcome::RequestConflict => Err(Error::RequestConflict),
    }
}

pub(super) async fn require_saved_merge_reservation(
    server: &Server,
    repo: &Repository,
    pull: u64,
    record: &PullMerge,
) -> Result<()> {
    let merge = cell_merge(record)?;
    let saved = reserve_merge_record(server, repo, pull, merge.clone()).await?;
    if saved != merge {
        return Err(Error::MergeConflict);
    }
    Ok(())
}

pub(super) async fn begin_merge(
    server: &Server,
    repo: &Repository,
    pull: u64,
    record: &PullMerge,
) -> Result<PullRequest> {
    transition_merge(server, repo, pull, record, PullMergeTransition::Begin).await
}
pub(super) async fn abort_merge(
    server: &Server,
    repo: &Repository,
    pull: u64,
    record: &PullMerge,
) -> Result<()> {
    transition_merge(server, repo, pull, record, PullMergeTransition::Abort)
        .await
        .map(drop)
}
pub(super) async fn complete_merge(
    server: &Server,
    repo: &Repository,
    pull: u64,
    record: &PullMerge,
) -> Result<PullRequest> {
    transition_merge(server, repo, pull, record, PullMergeTransition::Complete).await
}

pub(super) async fn capture_merge_effects(
    server: &Server,
    repo: &Repository,
    pull: u64,
    record: &PullMerge,
    on_default: bool,
    cleanup: Option<crate::cells::repository::pull_branch::CleanupPlan>,
) -> Result<()> {
    let routed = crate::app::repository_cell(server, repo)?;
    if !crate::app::command_output(
        routed
            .client
            .command::<CaptureMergeEffects>(
                &routed.target,
                crate::app::mutation_identity()?,
                CaptureMergeEffectsInput {
                    pull,
                    request_id: submission_id(&record.request_id)?,
                    on_default,
                    cleanup,
                },
            )
            .await,
    )? {
        return Err(Error::MergeConflict);
    }
    Ok(())
}

async fn transition_merge(
    server: &Server,
    repo: &Repository,
    pull: u64,
    record: &PullMerge,
    transition: PullMergeTransition,
) -> Result<PullRequest> {
    let routed = crate::app::repository_cell(server, repo)?;
    match crate::app::command_output(
        routed
            .client
            .command::<TransitionPullMerge>(
                &routed.target,
                crate::app::mutation_identity()?,
                TransitionPullMergeInput {
                    pull,
                    merge: cell_merge(record)?,
                    transition,
                },
            )
            .await,
    )? {
        TransitionPullMergeOutcome::Draft => Err(Error::DraftPull),
        TransitionPullMergeOutcome::Archived => Err(Error::Archived),
        TransitionPullMergeOutcome::Applied(pull) => Ok(from_pull(*pull)),
        TransitionPullMergeOutcome::NotFound => Err(Error::NotFound),
        TransitionPullMergeOutcome::Conflict => Err(Error::MergeConflict),
    }
}

fn merge_matches_cell(left: &crate::cells::repository::PullMerge, input: &NewPullMerge) -> bool {
    left.request_id == submission_id(&input.request_id).unwrap_or([0; 16])
        && left.method == input.method
        && left.pull_version == input.pull_version
        && left.base_oid == input.base_oid
        && left.head_oid == input.head_oid
        && left.message == input.message
        && left.bypass_rulesets == input.bypass_rulesets
        && left.tested_candidate.then_some(left.commit_oid.as_str())
            == input.tested_candidate_oid.as_deref()
}

fn from_merge(value: crate::cells::repository::PullMerge) -> PullMerge {
    PullMerge {
        request_id: Uuid::from_bytes(value.request_id).to_string(),
        author: value.author,
        method: value.method,
        pull_version: value.pull_version,
        base_oid: value.base_oid,
        head_oid: value.head_oid,
        commit_oid: value.commit_oid,
        message: value.message,
        created_at: value.created_at_ms,
        publication_plan: value.publication_plan,
        bypass_rulesets: value.bypass_rulesets,
        tested_candidate: value.tested_candidate,
    }
}
fn cell_merge(value: &PullMerge) -> Result<crate::cells::repository::PullMerge> {
    Ok(crate::cells::repository::PullMerge {
        request_id: submission_id(&value.request_id)?,
        author: value.author.clone(),
        method: value.method,
        pull_version: value.pull_version,
        base_oid: value.base_oid.clone(),
        head_oid: value.head_oid.clone(),
        commit_oid: value.commit_oid.clone(),
        message: value.message.clone(),
        created_at_ms: value.created_at,
        publication_plan: value.publication_plan.clone(),
        bypass_rulesets: value.bypass_rulesets.clone(),
        tested_candidate: value.tested_candidate,
    })
}
fn to_merge(
    input: &NewPullMerge,
    commit_oid: String,
    created_at_ms: u64,
    publication_plan: String,
) -> Result<crate::cells::repository::PullMerge> {
    Ok(crate::cells::repository::PullMerge {
        request_id: submission_id(&input.request_id)?,
        author: input.author.clone(),
        method: input.method,
        pull_version: input.pull_version,
        base_oid: input.base_oid.clone(),
        head_oid: input.head_oid.clone(),
        commit_oid,
        message: input.message.clone(),
        created_at_ms,
        publication_plan: Some(publication_plan),
        bypass_rulesets: input.bypass_rulesets.clone(),
        tested_candidate: input.tested_candidate_oid.is_some(),
    })
}
pub(super) fn from_pull(value: PullRecord) -> PullRequest {
    PullRequest {
        draft: value.draft,
        number: value.number,
        request_id: Uuid::from_bytes(value.create_submission_id).to_string(),
        author: value.author,
        title: value.title,
        body: value.body,
        state: value.state,
        base_ref: value.base_ref,
        base_oid: value.base_oid,
        retargeted_base: value.retargeted_base,
        head_ref: value.head_ref,
        head_repository: value.head_repository,
        head_oid: value.head_oid,
        label_ids: value.label_ids,
        assignees: value.assignees,
        merge_pending: value.merge_pending.map(from_merge),
        merge: value.merge.map(from_merge),
        review_decisions: value
            .review_decisions
            .into_iter()
            .map(|decision| PullReviewDecision {
                review: decision.review,
                author: decision.author,
                state: decision.state,
                commit_oid: decision.commit_oid,
                comparison: decision.comparison,
            })
            .collect(),
        version: value.version,
        created_at: value.created_at_ms,
        updated_at: value.updated_at_ms,
    }
}
pub(in crate::api) fn from_comment(
    value: crate::cells::repository::PullCommentRecord,
) -> PullComment {
    PullComment {
        number: value.number,
        author: value.author,
        body: value.body,
        version: value.version,
        created_at: value.created_at_ms,
        updated_at: value.updated_at_ms,
    }
}

pub(super) fn submission_id(value: &str) -> Result<[u8; 16]> {
    Uuid::parse_str(value)
        .map(Uuid::into_bytes)
        .map_err(|_| Error::Invalid("Submission ID must be a UUID"))
}
