use axum::{
    extract::{Path, State},
    http::{HeaderValue, Method, StatusCode, header},
    response::{IntoResponse as _, Response},
};
use crab_remote_git::Revision;
use gix_hash::ObjectId;
use serde_json::json;
use uuid::Uuid;

use super::{Hub, HubError, hub};
use crate::{
    app,
    auth::Principal,
    cells::repository::{GetPull, PullState},
    repository::Repository,
};

const PR_REVISION: &str = "refs/pr/";

pub(super) async fn model_url(
    State(hub): State<Hub>,
    Path((owner, name, number)): Path<(String, String, u64)>,
) -> Result<Response, HubError> {
    browser(&hub, &owner, &name, number)
}

pub(super) async fn typed_url(
    State(hub): State<Hub>,
    Path((kind, owner, name, number)): Path<(String, String, String, u64)>,
) -> Result<Response, HubError> {
    if !matches!(kind.as_str(), "datasets" | "spaces") {
        return Err(HubError::not_found());
    }
    browser(&hub, &owner, &name, number)
}

fn browser(hub: &Hub, owner: &str, name: &str, number: u64) -> Result<Response, HubError> {
    let origin = hub
        .server
        .auth
        .as_ref()
        .ok_or_else(HubError::unavailable)?
        .origin();
    let location = format!(
        "{}/{}/{}/pull/{number}",
        origin.trim_end_matches('/'),
        urlencoding::encode(owner),
        urlencoding::encode(name)
    );
    let location = HeaderValue::from_str(&location)
        .map_err(|_| HubError::bad_request("Invalid pull request URL"))?;
    // The browser origin authenticates its own viewer. This redirect does
    // not disclose whether the named repository or pull exists.
    Ok((
        StatusCode::TEMPORARY_REDIRECT,
        [(header::LOCATION, location)],
    )
        .into_response())
}

pub(super) async fn revision(
    hub: &Hub,
    repository: &Repository,
    value: &str,
) -> Result<Revision, HubError> {
    if value.starts_with(PR_REVISION) {
        let branch = branch(hub, repository, value).await?;
        hub::revision(&format!("refs/heads/{branch}"))
    } else {
        hub::revision(value)
    }
}

pub(super) async fn branch(
    hub: &Hub,
    repository: &Repository,
    value: &str,
) -> Result<String, HubError> {
    let Some(number) = value.strip_prefix(PR_REVISION) else {
        return Ok(value.to_owned());
    };
    let number = number
        .parse::<u64>()
        .ok()
        .filter(|number| *number > 0)
        .ok_or_else(HubError::revision_not_found)?;
    // Callers admit the current repository before resolving the alias.
    // Fork heads live in another visibility boundary.
    let cell = app::repository_cell(&hub.server, repository).map_err(app_error)?;
    let pull = app::query_output(
        cell.client
            .query::<GetPull>(cell.target, None, number)
            .await,
    )
    .map_err(app_error)?
    .filter(|pull| pull.head_repository.is_none() && pull.state == PullState::Open)
    .ok_or_else(HubError::revision_not_found)?;
    pull.head_ref
        .strip_prefix("refs/heads/")
        .map(str::to_owned)
        .ok_or_else(HubError::revision_not_found)
}

pub(super) struct Proposal {
    request: Uuid,
    pub(super) reference: String,
}

impl Proposal {
    pub(super) fn new() -> Self {
        let request = Uuid::now_v7();
        Self {
            request,
            reference: format!("refs/heads/hf-pr/{request}"),
        }
    }

    pub(super) async fn open(
        &self,
        hub: &Hub,
        repository: &Repository,
        writer: Principal,
        base: (&str, ObjectId),
        head: ObjectId,
        (title, description): (&str, &str),
    ) -> Result<u64, HubError> {
        let key = (
            repository.config.owner.clone(),
            repository.config.name.clone(),
        );
        let route = format!(
            "/api/repos/{}/{}/pulls",
            urlencoding::encode(&key.0),
            urlencoding::encode(&key.1)
        );
        let native = hub.native(writer.clone());
        let response = native
            .send(
                Method::POST,
                &route,
                Some(repository.id),
                Some(&json!({
                    "request_id": self.request,
                    "title": title,
                    "body": description,
                    "base_ref": base.0,
                    "head_ref": self.reference,
                    "expected": {"base_oid": base.1.to_string(), "head_oid": head.to_string()},
                })),
            )
            .await;
        match response {
            Ok(value) => value["number"].as_u64().ok_or_else(|| {
                HubError::internal("The native pull request did not return a number")
            }),
            Err(failure) => {
                // A rejected request has no PR to retain this branch. Keep it
                // on ambiguous failures because the native write may have landed.
                if matches!(
                    failure.status,
                    StatusCode::BAD_REQUEST
                        | StatusCode::UNPROCESSABLE_ENTITY
                        | StatusCode::FORBIDDEN
                        | StatusCode::CONFLICT
                ) && let Err(error) = crate::git::receive::delete_reference(
                    hub.server.clone(),
                    writer,
                    key,
                    self.reference.clone(),
                    head,
                )
                .await
                {
                    tracing::debug!(repository = %repository.id, %error, "Hub could not remove a rejected pull request branch");
                }
                Err(HubError::native(failure))
            }
        }
    }
}

fn app_error(error: app::Error) -> HubError {
    HubError::from_response(&error.into_response())
}
