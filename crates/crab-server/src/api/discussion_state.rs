use super::write::rejected;
use crate::{
    api::{issues, profiles::attribution::Authors, pulls, reactions},
    app::{self, Error},
    auth::Principal,
    cells::repository::collaboration::{
        Subject, SubjectKind, Target,
        state::{self, ChangeState, Outcome},
    },
    server::Server,
};
use axum::{
    Extension, Json, Router,
    extract::{Path, State, rejection::JsonRejection},
    middleware,
    response::IntoResponse,
    routing::post,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

type Result<T> = std::result::Result<T, super::write::ResponseError>;

pub(super) fn routes(server: Arc<Server>) -> Router<Arc<Server>> {
    Router::new()
        .route(
            "/api/repos/{owner}/{name}/issues/{number}/state",
            post(issue),
        )
        .route("/api/repos/{owner}/{name}/pulls/{number}/state", post(pull))
        .layer(axum::extract::DefaultBodyLimit::max(80 * 1024))
        .route_layer(middleware::from_fn_with_state(server, app::admit))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    request_id: String,
    version: u64,
    state: state::State,
    reason: Option<crate::cells::repository::issues::lifecycle::Reason>,
    body: Option<String>,
}

async fn issue(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, number)): Path<(String, String, u64)>,
    input: std::result::Result<Json<Input>, JsonRejection>,
) -> Result<Json<Value>> {
    change(
        &server,
        &principal,
        (owner, name),
        Subject {
            kind: SubjectKind::Issue,
            number,
        },
        input
            .map_err(Error::from)
            .map_err(IntoResponse::into_response)?
            .0,
    )
    .await
}

async fn pull(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, number)): Path<(String, String, u64)>,
    input: std::result::Result<Json<Input>, JsonRejection>,
) -> Result<Json<Value>> {
    change(
        &server,
        &principal,
        (owner, name),
        Subject {
            kind: SubjectKind::Pull,
            number,
        },
        input
            .map_err(Error::from)
            .map_err(IntoResponse::into_response)?
            .0,
    )
    .await
}

async fn change(
    server: &Arc<Server>,
    principal: &Principal,
    key: (String, String),
    mut subject: Subject,
    input: Input,
) -> Result<Json<Value>> {
    let repo = app::repository(server, principal, &key).map_err(IntoResponse::into_response)?;
    subject.number = app::number(subject.number).map_err(rejected)?;
    app::number(input.version).map_err(rejected)?;
    if let Some(body) = &input.body {
        app::body(body, true).map_err(rejected)?;
    }
    let author = app::actor(principal).map_err(IntoResponse::into_response)?;
    let routed = app::repository_cell(server, &repo).map_err(IntoResponse::into_response)?;
    let submission_id = app::submission_id(&input.request_id).map_err(rejected)?;
    let candidates = if subject.kind == SubjectKind::Pull && input.state == state::State::Open {
        vec![(subject.number, input.version)]
    } else {
        vec![]
    };
    let repository = repo.id;
    let actor = (&author).into();
    let output = pulls::reopen::with_available(
        server,
        principal,
        &repo,
        candidates,
        pulls::reopen::Access::AuthorOrTriage,
        move |available, grant| async move {
            app::command_output(
                routed
                    .client
                    .command::<ChangeState>(
                        &routed.target,
                        app::mutation_identity()?,
                        state::Input {
                            submission_id,
                            subject,
                            actor,
                            can_triage: grant.principal.can_triage(repository),
                            can_mark_duplicate: grant.principal.can_write(repository),
                            can_post_locked: super::discussion_target::can_manage(
                                &grant.principal,
                                repository,
                                subject.kind,
                            ),
                            version: input.version,
                            state: input.state,
                            reason: input.reason,
                            body: input.body,
                            reopen_comparison: available.get(&subject.number).cloned(),
                        },
                    )
                    .await,
            )
        },
    )
    .await
    .map_err(IntoResponse::into_response)?;
    let comment = match output {
        Outcome::Applied(comment) => comment,
        Outcome::Rejected(state::Rejection::Locked) => {
            return Err(rejected(Error::ConversationLocked).into());
        }
        Outcome::Rejected(state::Rejection::Archived) => {
            return Err(rejected(Error::Archived).into());
        }
        Outcome::Rejected(state::Rejection::NotFound) => {
            return Err(rejected(Error::NotFound).into());
        }
        Outcome::Rejected(state::Rejection::Forbidden) => {
            return Err(rejected(Error::Forbidden).into());
        }
        Outcome::Rejected(state::Rejection::Conflict) => {
            return Err(rejected(Error::Conflict).into());
        }
        Outcome::RequestConflict => return Err(Error::RequestConflict.into_response().into()),
        Outcome::Rejected(state::Rejection::InvalidState) => {
            return Err(rejected(Error::Invalid(
                "The requested discussion state or close reason is invalid",
            ))
            .into());
        }
        Outcome::Rejected(state::Rejection::MergePending) => {
            return Err(rejected(Error::MergePending).into());
        }
        Outcome::Rejected(state::Rejection::BranchesUnavailable) => {
            return Err(rejected(Error::PullBranchesUnavailable).into());
        }
    };
    let value = if let Some(comment) = comment {
        let (actor, target) = match &comment {
            state::Comment::Issue(value) => (
                &value.author,
                Target::IssueComment {
                    issue: subject.number,
                    number: value.number,
                },
            ),
            state::Comment::Pull(value) => (
                &value.author,
                Target::PullComment {
                    pull: subject.number,
                    number: value.number,
                },
            ),
        };
        let authors = Authors::load(server, principal, std::iter::once(actor))
            .await
            .map_err(IntoResponse::into_response)?;
        let reaction = reactions::one(server, &repo, &author, target)
            .await
            .map_err(IntoResponse::into_response)?;
        match comment {
            state::Comment::Issue(value) => {
                issues::view::comment(&authors, &value, &author, false, &reaction)
            }
            state::Comment::Pull(value) => pulls::comments::comment_view(
                &authors,
                &pulls::storage::from_comment(value),
                &author,
                &reaction,
            ),
        }
    } else {
        Value::Null
    };
    // Enrichment can cross Directory/native awaits; response visibility still
    // requires the caller's current repository membership after that work.
    app::membership(server, principal, &repo)
        .await
        .map_err(IntoResponse::into_response)?;
    Ok(Json(json!({"comment":value})))
}

#[cfg(test)]
#[path = "discussion_state_tests.rs"]
mod tests;
