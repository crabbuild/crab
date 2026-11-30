use std::{sync::Arc, time::Duration};

use axum::{
    Extension, Json, Router,
    extract::{Path, Query, State},
    routing::get,
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{
    MergeCheckTarget, MergeRequirements,
    git::PullGit,
    merge, merge_methods, requirements,
    storage::{self, MergeMethod, NewPullMerge, PullMerge, PullRequest, PullState},
};
use crate::{
    app::{self, Error, Result},
    auth::{Identity, Principal},
    cells::repository::pull_auto_merge::{self as cell, Change, Job, Outcome, Stop, TrackedHead},
    repository::{Repository, settings},
    server::Server,
};

mod queue;
mod tracking;
mod worker;
pub(crate) use worker::run;

const TTL: Duration = Duration::from_secs(300);
type Address = (String, String, u64);

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route("/api/repos/{owner}/{name}/pulls/queue", get(list_queue))
        .route(
            "/api/repos/{owner}/{name}/pulls/{number}/merge-queue/priority",
            axum::routing::put(prioritize),
        )
        .route(
            "/api/repos/{owner}/{name}/pulls/{number}/auto-merge",
            get(detail).put(enable).delete(disable),
        )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QueueQuery {
    branch: String,
    before: Option<String>,
}

async fn list_queue(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name)): Path<(String, String)>,
    Query(input): Query<QueueQuery>,
) -> Result<Json<cell::list::Page>> {
    let repo = app::repository(&server, &principal, &(owner, name))?;
    let access = app::membership(&server, &principal, &repo).await?;
    let routed = app::repository_cell(&server, &repo)?;
    let page = app::query_output(
        routed
            .client
            .query::<cell::list::List>(
                &routed.target,
                None,
                cell::list::Query {
                    branch: input.branch,
                    before: input.before,
                    actor: app::repository_actor(&principal)?,
                    can_write: access.principal.can_write(repo.id),
                    can_admin: access.principal.can_admin(repo.id),
                },
            )
            .await,
    )?;
    app::membership(&server, &principal, &repo).await?;
    Ok(Json(page))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PriorityInput {
    request_id: Uuid,
    queue_id: Uuid,
}

async fn prioritize(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, number)): Path<Address>,
    Json(input): Json<PriorityInput>,
) -> Result<Json<Value>> {
    let repo = app::repository(&server, &principal, &(owner, name))?;
    let pull = storage::pull(&server, &repo, app::number(number)?)
        .await?
        .ok_or(Error::NotFound)?;
    let policy = settings::queue_policy(&server, &repo, &pull.base_ref).await?;
    if !app::membership(&server, &principal, &repo)
        .await?
        .principal
        .can_admin(repo.id)
    {
        return Err(Error::Forbidden);
    }
    change(
        &server,
        &repo,
        Change::Prioritize(cell::Priority {
            pull: number,
            id: input.queue_id,
            request_id: input.request_id,
            actor: app::repository_actor(&principal)?,
            configured_queue_required: settings::configured_queue_required(&repo, &pull.base_ref),
            ruleset_queue_required: policy.ruleset,
        }),
    )
    .await?;
    Ok(Json(json!({ "request_id": input.request_id })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Enable {
    request_id: Uuid,
    version: u64,
    base_oid: String,
    head_oid: String,
    method: MergeMethod,
    #[serde(default)]
    queue: bool,
    #[serde(default)]
    when_ready: bool,
    #[serde(default)]
    message: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Disable {
    request_id: Uuid,
}

pub(super) async fn current(
    server: &Server,
    repo: &Repository,
    pull: u64,
) -> Result<Option<cell::State>> {
    let routed = app::repository_cell(server, repo)?;
    app::query_output(
        routed
            .client
            .query::<cell::Get>(&routed.target, None, pull)
            .await,
    )
}

async fn edit(server: &Server, repo: &Repository, change: Change) -> Result<Outcome> {
    let routed = app::repository_cell(server, repo)?;
    app::command_output(
        routed
            .client
            .command::<cell::Edit>(&routed.target, app::mutation_identity()?, change)
            .await,
    )
}

fn changed(outcome: Outcome) -> Result<()> {
    match outcome {
        Outcome::Saved => Ok(()),
        Outcome::Changed | Outcome::CandidateNeedsConfirmation => Err(Error::AutoMergeChanged),
        Outcome::Disabled => Err(Error::AutoMergeDisabled),
        Outcome::Archived => Err(Error::Archived),
        Outcome::MergePending => Err(Error::MergePending),
        Outcome::QueueRequired => Err(Error::MergeQueueRequired),
    }
}

async fn change(server: &Server, repo: &Repository, change: Change) -> Result<()> {
    changed(edit(server, repo, change).await?)
}

pub(super) async fn candidate_change(
    server: &Server,
    repo: &Repository,
    change: Change,
) -> Result<bool> {
    match edit(server, repo, change).await? {
        Outcome::CandidateNeedsConfirmation => Ok(false),
        outcome => changed(outcome).map(|()| true),
    }
}

async fn view(
    server: &Server,
    repo: &Repository,
    principal: &Principal,
    pull: &PullRequest,
) -> Result<Json<Value>> {
    let actor = app::repository_actor(principal)?;
    let grant = app::membership(server, principal, repo).await?;
    let can_write = grant.principal.can_write(repo.id);
    let (settings, state, queue_required) = tokio::try_join!(
        merge_methods::load_for_ref(server, repo, &pull.base_ref),
        current(server, repo, pull.number),
        settings::requires_merge_queue(server, repo, &pull.base_ref),
    )?;
    let active = state.as_ref().is_some_and(|state| state.stopped.is_none());
    let available = can_write
        && principal.is_user()
        && !active
        && !pull.draft
        && pull.state == PullState::Open
        && pull.merge_pending.is_none()
        && !settings::load_lifecycle(server, repo).await?.archived;
    let (can_enqueue, can_wait_for_queue) = if available && (queue_required || settings.merge_queue)
    {
        let tips = match PullGit::open(server, repo, pull.head_repository).await {
            Ok(git) => git.tips(&pull.base_ref, &pull.head_ref),
            Err(Error::NotFound) => None,
            Err(error) => return Err(error),
        };
        match tips {
            Some((base, head)) if base != head => {
                let report =
                    queue_requirements(server, repo, pull, &grant, (&base, &head), None).await?;
                let available = !report.checks.is_empty()
                    && !report.updates_restricted
                    && report.permits_method(settings.merge_queue_method);
                (
                    available && report.satisfied,
                    available && queue_required && !report.satisfied,
                )
            }
            _ => (false, false),
        }
    } else {
        (false, false)
    };
    Ok(Json(json!({
        "can_enable": settings.auto_merge && available && !queue_required,
        "can_enqueue": can_enqueue,
        "can_wait_for_queue": can_wait_for_queue,
        "queue_method": settings.merge_queue_method,
        "queue_builds": settings.merge_queue_builds,
        "queue_timeout_minutes": settings.merge_queue_timeout_minutes,
        "can_disable": active && pull.merge_pending.is_none() && (can_write || super::same_author(&pull.author, &actor)),
        "request": state.map(|state| json!({"request_id": state.job.id, "method": state.job.method,
            "head_oid": state.job.current_head_oid(), "scheduled_by": state.job.actor.name, "stopped": state.stopped,
            "queue": state.job.queue.is_some(),
            "waiting_for_queue": state.job.waiting_for_queue(), "first": state.first,
            "testing": state.ahead.is_some() && state.job.queue.and_then(|queue| queue.testing)
                .is_some_and(|attempt| attempt.order_revision == state.order_revision)})),
    })))
}

async fn detail(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, number)): Path<Address>,
) -> Result<Json<Value>> {
    let repo = app::repository(&server, &principal, &(owner, name))?;
    let pull = storage::pull(&server, &repo, app::number(number)?)
        .await?
        .ok_or(Error::NotFound)?;
    view(&server, &repo, &principal, &pull).await
}

async fn enable(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, number)): Path<Address>,
    Json(input): Json<Enable>,
) -> Result<Json<Value>> {
    let repo = app::repository(&server, &principal, &(owner, name))?;
    let number = app::number(number)?;
    if !principal.is_user()
        || !app::membership(&server, &principal, &repo)
            .await?
            .principal
            .can_write(repo.id)
    {
        return Err(Error::MergePermission);
    }
    let actor = app::repository_actor(&principal)?;
    if input.queue && (!input.method.supports_queue() || !input.message.is_empty()) {
        return Err(Error::Invalid(
            "The merge queue prepares its own candidate and commit message",
        ));
    }
    if input.when_ready && !input.queue {
        return Err(Error::Invalid("Merge when ready requires the merge queue"));
    }
    let message = |head: &str| {
        if input.queue {
            Ok(String::new())
        } else {
            merge::message(input.method, &input.message, number, head)
        }
    };
    let account = crate::repository::access::credential_account(&server, &principal)
        .await?
        .ok_or(Error::NotFound)?;
    if durable_principal(&server, &repo, account, Identity::from(&actor.attribution))
        .await?
        .is_none()
    {
        return Err(Error::Invalid(
            "Scheduling auto-merge requires durable Write access",
        ));
    }
    let pull = storage::pull(&server, &repo, number)
        .await?
        .ok_or(Error::NotFound)?;
    if let Some(saved) = current(&server, &repo, number).await?
        && saved.job.id == input.request_id
    {
        if saved.job.account != account
            || saved.job.method != input.method
            || saved.job.uses_queue() != input.queue
            || saved.job.when_ready != input.when_ready
            || saved.job.head_oid != input.head_oid
            || saved.job.initial_base_oid != input.base_oid
            || saved.job.initial_version != input.version
            || saved.job.message != message(&saved.job.head_ref)?
        {
            return Err(Error::AutoMergeChanged);
        }
        return view(&server, &repo, &principal, &pull).await;
    }
    let _read = crate::api::read_admission::acquire_bulk(&server).map_err(|_| Error::MergeBusy)?;
    let (configured, queue_policy) = tokio::try_join!(
        merge_methods::load_for_ref(&server, &repo, &pull.base_ref),
        settings::queue_policy(&server, &repo, &pull.base_ref),
    )?;
    let fork = pull
        .head_repository
        .map(|id| super::git::fork_repository(&server, &repo, id))
        .transpose()?;
    let comparison = tracking::comparison(&repo, &pull, fork.as_deref()).await?;
    if input.request_id.is_nil()
        || pull.version != input.version
        || comparison
            .as_ref()
            .is_none_or(|refs| refs.base != input.base_oid || refs.head != input.head_oid)
        || input.base_oid == input.head_oid
    {
        return Err(Error::AutoMergeChanged);
    }
    if input.queue {
        if input.when_ready && !queue_policy.required() {
            return Err(Error::Invalid(
                "Merge when ready is available on branches that require the merge queue",
            ));
        }
        let grant = app::membership(&server, &principal, &repo).await?;
        let report = queue_requirements(
            &server,
            &repo,
            &pull,
            &grant,
            (&input.base_oid, &input.head_oid),
            None,
        )
        .await?;
        report.require_method(input.method)?;
        if !input.when_ready || report.updates_restricted {
            report.enforce()?;
        }
        if report.checks.is_empty() {
            return Err(Error::MergeCandidateChecks);
        }
    } else if !input.method.preserves_linear_history()
        && super::requires_linear_history(&server, &repo, &pull.base_ref).await?
    {
        return Err(Error::MergeLinearHistory);
    }
    change(
        &server,
        &repo,
        Change::Arm {
            queue: input.queue,
            configured_queue_required: settings::configured_queue_required(&repo, &pull.base_ref),
            ruleset_queue_required: queue_policy.ruleset,
            version: input.version,
            job: Box::new(Job {
                pull: number,
                id: input.request_id,
                account,
                actor: actor.attribution.clone(),
                base_ref: pull.base_ref.clone(),
                head_ref: pull.head_ref.clone(),
                head_repository: pull.head_repository,
                tracked_head: comparison.filter(|_| !input.queue).and_then(|refs| {
                    refs.head_version.map(|version| TrackedHead {
                        oid: refs.head,
                        version,
                    })
                }),
                head_oid: input.head_oid,
                initial_base_oid: input.base_oid,
                initial_version: input.version,
                generation: if input.queue {
                    configured.merge_queue_generation
                } else {
                    configured.auto_merge_generation
                },
                queue_method_revision: if input.queue {
                    configured.merge_queue_method_revision
                } else {
                    0
                },
                comparison_revision: pull.retargeted_base.as_ref().map(|base| base.revision),
                method: input.method,
                message: message(&pull.head_ref)?,
                when_ready: input.when_ready,
                queue: None,
            }),
        },
    )
    .await?;
    view(&server, &repo, &principal, &pull).await
}

async fn disable(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, number)): Path<Address>,
    Json(input): Json<Disable>,
) -> Result<Json<Value>> {
    let repo = app::repository(&server, &principal, &(owner, name))?;
    let number = app::number(number)?;
    let (send, response) = tokio::sync::oneshot::channel();
    let worker = Arc::clone(&server);
    server.receives.spawn(async move {
        let repo = &repo;
        let server = &worker;
        let done = with_lock(server, repo, number, |_cancel| async move {
            let pull = storage::pull(server, repo, number)
                .await?
                .ok_or(Error::NotFound)?;
            let grant = app::membership(server, &principal, repo).await?;
            if !grant.principal.can_write(repo.id)
                && !super::same_author(&pull.author, &app::repository_actor(&principal)?)
            {
                return Err(Error::Forbidden);
            }
            stop(server, repo, number, input.request_id, Stop::Canceled).await?;
            view(server, repo, &principal, &pull).await
        })
        .await;
        let _ = send.send(done);
    });
    response.await.map_err(|_| Error::MergeBusy)?
}

async fn with_lock<T, F, Fut>(server: &Server, repo: &Repository, number: u64, work: F) -> Result<T>
where
    F: FnOnce(CancellationToken) -> Fut,
    Fut: std::future::Future<Output = Result<T>>,
{
    crab_remote::publication::with_internal_lease(
        &repo.store,
        &repo.layout,
        &merge::lease_name(number),
        TTL,
        &server.cancellation,
        work,
    )
    .await
}

async fn stop(server: &Server, repo: &Repository, pull: u64, id: Uuid, reason: Stop) -> Result<()> {
    change(
        server,
        repo,
        Change::Disarm {
            pull,
            id,
            reason,
            front_revision: None,
        },
    )
    .await
}

async fn durable_principal(
    server: &Server,
    repo: &Repository,
    account: Uuid,
    actor: Identity,
) -> Result<Option<Principal>> {
    match app::membership(
        server,
        &Principal::auto_merge(repo.id, account, actor),
        repo,
    )
    .await
    {
        Ok(grant) => Ok(grant
            .principal
            .can_write(repo.id)
            .then_some(grant.principal)),
        Err(Error::NotFound) => Ok(None),
        Err(error) => Err(error),
    }
}

fn matches_attempt(state: &cell::State, pending: &PullMerge) -> bool {
    let job = &state.job;
    if job.waiting_for_queue() {
        return false;
    }
    let tested = pending
        .tested_candidate
        .then_some(pending.commit_oid.as_str());
    pending.request_id
        == job
            .publication_id(
                pending.pull_version,
                &pending.base_oid,
                tested,
                state.order_revision,
            )
            .to_string()
        && pending.head_oid == job.current_head_oid()
        && pending.method == job.method
        && pending.message == job.message
        && pending.author.authority
            == crate::auth::ActorAuthority::Account {
                account: job.account,
            }
        && pending.bypass_rulesets.is_empty()
        && pending.tested_candidate == job.queue.is_some()
}

pub(super) async fn active_queue(
    server: &Server,
    repo: &Repository,
    number: u64,
) -> Result<Option<cell::State>> {
    Ok(current(server, repo, number)
        .await?
        .filter(|state| state.stopped.is_none() && state.job.queue.is_some()))
}

pub(super) async fn require_direct_access(
    server: &Server,
    repo: &Repository,
    number: u64,
) -> Result<()> {
    if active_queue(server, repo, number).await?.is_some() {
        return Err(Error::MergeQueued);
    }
    Ok(())
}

async fn queue_requirements(
    server: &Server,
    repo: &Repository,
    pull: &PullRequest,
    grant: &app::Membership,
    (base, head): (&str, &str),
    tested: Option<&str>,
) -> Result<MergeRequirements> {
    requirements(
        server,
        repo,
        pull,
        Some(base),
        head,
        grant,
        &grant.merge_reviewers(server).await?,
        MergeCheckTarget::Queue(tested),
    )
    .await
}

pub(super) async fn authorize(
    server: &Server,
    repo: &Repository,
    principal: &Principal,
    pending: &PullMerge,
    number: u64,
    source: &Repository,
) -> Result<()> {
    let state = current(server, repo, number).await?;
    let active = state
        .filter(|state| {
            state.stopped.is_none()
                && (state.job.queue.is_none() || state.first)
                && matches_attempt(state, pending)
        })
        .ok_or(Error::AutoMergeDisabled)?;
    let (settings, queue_required) = tokio::try_join!(
        merge_methods::load_for_ref(server, repo, &active.job.base_ref),
        settings::requires_merge_queue(server, repo, &active.job.base_ref),
    )?;
    if queue_required && active.job.queue.is_none() {
        return Err(Error::MergeQueueRequired);
    }
    if (active.job.queue.is_none() && !settings.enabled.contains(&pending.method))
        || !active.job.enabled(&settings, queue_required)
        || !principal.can_write(repo.id)
    {
        return Err(Error::AutoMergeDisabled);
    }
    // The receive path holds the comparison ref leases here. Checking the
    // transaction protects a reserved merge from delete and recreate races
    // that happen to restore the same SHA.
    if let Some(head) = &active.job.tracked_head
        && !tracking::unchanged(source, &active.job.head_ref, head).await?
    {
        return Err(Error::MergeConflict);
    }
    Ok(())
}
