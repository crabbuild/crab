use axum::{
    Json,
    extract::{Path, State},
    http::{Method, StatusCode},
};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Caller, Hub, HubError};
use crate::auth::personal_tokens::Scope;

pub(super) async fn delete_branch(
    State(hub): State<Hub>,
    Caller(principal): Caller,
    Path((kind, owner, name, branch)): Path<(String, String, String, String)>,
) -> Result<StatusCode, HubError> {
    let (repository, writer) = hub.writer(&principal, &kind, &owner, &name).await?;
    let reference = crate::api::branch_ref(&branch).map_err(HubError::bad_request)?;
    let tip = repository
        .ref_oid(&reference)
        .await
        .map_err(HubError::service)?
        .ok_or_else(HubError::revision_not_found)?;
    let route = format!(
        "/api/repos/{}/{}/branches",
        urlencoding::encode(&owner),
        urlencoding::encode(&name),
    );
    hub.native(writer)
        .send(
            Method::DELETE,
            &route,
            Some(repository.id),
            Some(&json!({"name": branch, "expected_oid": tip})),
        )
        .await
        .map_err(HubError::native)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RepositorySettings {
    visibility: Option<crate::catalog::visibility::Visibility>,
    private: Option<bool>,
    gated: Option<Value>,
}

pub(super) async fn update_settings(
    State(hub): State<Hub>,
    Caller(principal): Caller,
    Path((kind, owner, name)): Path<(String, String, String)>,
    Json(input): Json<RepositorySettings>,
) -> Result<StatusCode, HubError> {
    use crate::catalog::visibility::Visibility;

    let (repository, writer) = hub.writer(&principal, &kind, &owner, &name).await?;
    if input.gated.is_some_and(|value| value != false) {
        return Err(HubError::bad_request("Gated repositories are not served"));
    }
    let visibility = match (input.visibility, input.private) {
        (Some(_), Some(_)) => return Err(HubError::bad_request("Choose one visibility setting")),
        (None, None) => return Ok(StatusCode::NO_CONTENT),
        (Some(value), None) => value,
        (None, Some(true)) => Visibility::Private,
        (None, Some(false)) => Visibility::Public,
    };
    let native = hub.native(writer);
    let route = format!("/api/repositories/{}/visibility", repository.id);
    let current = native.get(&route).await.map_err(management_error)?;
    native
        .send(
            Method::PUT,
            &route,
            Some(repository.id),
            Some(&json!({
                "version": current["setting"]["version"],
                "value": visibility,
                "confirmation": format!("{}/{}", repository.config.owner, repository.config.name),
            })),
        )
        .await
        .map_err(management_error)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub(super) struct DeleteRepository {
    name: String,
    organization: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
}

pub(super) async fn delete_repository(
    State(hub): State<Hub>,
    Caller(principal): Caller,
    Json(input): Json<DeleteRepository>,
) -> Result<StatusCode, HubError> {
    let (login, _) = hub.login(&principal).await?;
    let owner = input.organization.as_deref().unwrap_or(&login);
    let kind = repo_kind(input.kind.as_deref())?;
    let (repository, writer) = hub.writer(&principal, kind, owner, &input.name).await?;
    if !writer
        .personal_token()
        .is_some_and(|token| token.has(Scope::DeleteRepo))
    {
        return Err(HubError::new(
            StatusCode::FORBIDDEN,
            "Repository deletion requires the delete_repo token scope",
        ));
    }
    let native = hub.native(writer);
    let route = format!("/api/repositories/{}/deletion", repository.id);
    let status = native.get(&route).await.map_err(management_error)?;
    if status["can_delete"] != true {
        return Err(HubError::new(
            StatusCode::FORBIDDEN,
            "Repository deletion is restricted",
        ));
    }
    native
        .send(
            Method::DELETE,
            &route,
            Some(repository.id),
            Some(&json!({
                "request_id": Uuid::now_v7(),
                "version": status["version"],
                "confirmation": format!("{}/{}", repository.config.owner, repository.config.name),
            })),
        )
        .await
        .map_err(management_error)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct MoveRepository {
    from_repo: String,
    to_repo: String,
    #[serde(rename = "type")]
    kind: Option<String>,
}

pub(super) async fn move_repository(
    State(hub): State<Hub>,
    Caller(principal): Caller,
    Json(input): Json<MoveRepository>,
) -> Result<StatusCode, HubError> {
    let (owner, name) = address(&input.from_repo)?;
    let (destination, new_name) = address(&input.to_repo)?;
    let (repository, writer) = hub
        .writer(&principal, repo_kind(input.kind.as_deref())?, owner, name)
        .await?;
    let native = hub.native(writer.clone());
    if !owner.eq_ignore_ascii_case(destination) {
        let (login, _) = hub.login(&writer).await?;
        let recipient = if destination.eq_ignore_ascii_case(&login) {
            json!({"kind": "account", "handle": login})
        } else {
            let organization = native
                .get(&format!(
                    "/api/organizations/by-handle/{}",
                    urlencoding::encode(destination)
                ))
                .await
                .map_err(management_error)?;
            if organization["role"] != "owner" || organization["can_create"] != true {
                return Err(HubError::new(
                    StatusCode::FORBIDDEN,
                    "The caller must be able to accept the transfer in the destination",
                ));
            }
            json!({"kind": "organization", "id": organization["organization"]["id"]})
        };
        let route = format!("/api/repositories/{}/transfer", repository.id);
        let current = native.get(&route).await.map_err(management_error)?;
        // Reuse a matching offer if the preceding request stopped after
        // proposing it. The destination still applies its native acceptance policy.
        let offer = &current["offer"];
        let id = if offer["state"] == "pending"
            && offer["to"]["owner"]
                .as_str()
                .is_some_and(|owner| owner.eq_ignore_ascii_case(destination))
            && offer["to"]["name"] == new_name
        {
            offer["id"].clone()
        } else {
            native
                .send(
                    Method::POST,
                    &route,
                    Some(repository.id),
                    Some(&json!({
                        "request_id": Uuid::now_v7(),
                        "version": current["version"],
                        "recipient": recipient,
                        "name": new_name,
                    })),
                )
                .await
                .map_err(management_error)?["id"]
                .clone()
        };
        let id = id
            .as_str()
            .and_then(|id| Uuid::try_parse(id).ok())
            .ok_or_else(|| HubError::internal("The native transfer did not return an ID"))?;
        native
            .send(
                Method::PUT,
                &format!("/api/repository-transfers/{id}"),
                Some(repository.id),
                Some(&json!({"decision": "accept"})),
            )
            .await
            .map_err(management_error)?;
        return Ok(StatusCode::NO_CONTENT);
    }
    let route = format!("/api/repositories/{}/name", repository.id);
    let current = native.get(&route).await.map_err(management_error)?;
    native
        .send(
            Method::PUT,
            &route,
            Some(repository.id),
            Some(&json!({
                "request_id": Uuid::now_v7(),
                "version": current["version"],
                "name": new_name,
            })),
        )
        .await
        .map_err(management_error)?;
    Ok(StatusCode::NO_CONTENT)
}

fn address(value: &str) -> Result<(&str, &str), HubError> {
    value
        .split_once('/')
        .filter(|(owner, name)| !owner.is_empty() && !name.is_empty() && !name.contains('/'))
        .ok_or_else(|| HubError::bad_request("Use an OWNER/NAME repository ID"))
}

fn repo_kind(value: Option<&str>) -> Result<&'static str, HubError> {
    match value {
        None | Some("model") => Ok("models"),
        Some("dataset") => Ok("datasets"),
        Some("space") => Ok("spaces"),
        _ => Err(HubError::bad_request("Unknown Hub repository type")),
    }
}

fn management_error(failure: crate::github::Failure) -> HubError {
    if failure.status == StatusCode::NOT_FOUND {
        HubError::repository_not_found()
    } else {
        HubError::native(failure)
    }
}
