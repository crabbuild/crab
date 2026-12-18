//! Token-authenticated planning operations delegated to the native planning and policy APIs.
use std::{collections::BTreeMap, sync::Arc};

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, Query},
    http::{Method, StatusCode},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{
    native::{Failure, Outcome, query},
    repository_admin::{Target, changed, require},
    rest::Rest,
};
use crate::{auth::personal_tokens::Scope, server::Server};

pub(super) fn routes() -> Router<Arc<Server>> {
    let projects = Router::new()
        .route("/projects", get(read))
        .route("/projects/{project}", get(read))
        .route("/projects/{project}/items", get(items))
        .route("/projects/commands", post(submit))
        .layer(DefaultBodyLimit::max(96 * 1024));
    Router::new()
        .nest("/api/v3/crab/orgs/{organization}", projects.clone())
        .nest(
            "/api/v3/crab/repos/{owner}/{repo}",
            projects
                .route("/projects/templates", get(templates))
                .route("/rulesets", get(rulesets))
                .route("/rulesets/check", get(check)),
        )
}

#[derive(Deserialize)]
struct Address {
    organization: Option<Uuid>,
    owner: Option<String>,
    repo: Option<String>,
    project: Option<Uuid>,
}

impl Address {
    async fn resolve(&self, rest: &Rest) -> Outcome<(String, Option<Uuid>)> {
        if let Some(id) = self.organization {
            // Project visibility and access to linked source repositories are independent.
            require(rest, Scope::Repo)?;
            require(rest, Scope::ReadOrg)?;
            return Ok((format!("/api/organizations/{id}"), None));
        }
        let (Some(owner), Some(name)) = (&self.owner, &self.repo) else {
            return Err(Failure::invalid("Choose a project scope"));
        };
        let target = Target::lookup(rest, owner, name).await?;
        Ok((format!("/api/repos/{}", target.name), Some(target.id)))
    }

    async fn get(&self, rest: &Rest, suffix: &str, params: Params) -> Outcome<Json<Value>> {
        let (root, repository) = self.resolve(rest).await?;
        let pairs: Vec<_> = params
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let path = format!("{root}/{suffix}?{}", query(&pairs));
        let mut value = rest
            .context
            .native
            .send(Method::GET, &path, repository, None)
            .await?;
        if !value.is_object() {
            return Err(super::unavailable());
        }
        if let Some(id) = repository {
            if self.resolve(rest).await?.1 != repository {
                return Err(changed());
            }
            value["repository_id"] = json!(id);
        }
        Ok(Json(value))
    }
}

type Params = BTreeMap<String, String>;

async fn read(
    rest: Rest,
    Path(address): Path<Address>,
    Query(params): Query<Params>,
) -> Outcome<Json<Value>> {
    let path = match address.project {
        Some(id) => format!("projects/{id}"),
        None => "projects".to_owned(),
    };
    address.get(&rest, &path, params).await
}

async fn items(
    rest: Rest,
    Path(address): Path<Address>,
    Query(params): Query<Params>,
) -> Outcome<Json<Value>> {
    let id = address
        .project
        .ok_or_else(|| Failure::invalid("Choose a project"))?;
    address
        .get(&rest, &format!("projects/{id}/items"), params)
        .await
}

async fn templates(rest: Rest, Path(address): Path<Address>) -> Outcome<Json<Value>> {
    address
        .get(&rest, "projects/templates", Params::new())
        .await
}

async fn rulesets(rest: Rest, Path(address): Path<Address>) -> Outcome<Json<Value>> {
    address.get(&rest, "rulesets", Params::new()).await
}

async fn check(
    rest: Rest,
    Path(address): Path<Address>,
    Query(params): Query<Params>,
) -> Outcome<Json<Value>> {
    address.get(&rest, "rulesets/check", params).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Submission {
    repository_id: Option<Uuid>,
    request_id: Uuid,
    command: Value,
}

async fn submit(
    rest: Rest,
    Path(address): Path<Address>,
    Json(input): Json<Submission>,
) -> Outcome<Json<Value>> {
    let (root, repository) = address.resolve(&rest).await?;
    if repository != input.repository_id {
        return Err(changed());
    }
    // The native command enums also contain access-control and issue mutations.
    // Expose only planning edits. The native endpoint validates their full shape.
    match input.command["kind"].as_str() {
        Some("create" | "edit" | "item" | "remove") => (),
        Some("copy") if repository.is_some() => (),
        Some("repository") if address.organization.is_some() => (),
        _ => return Err(Failure::invalid("Unsupported project operation")),
    }
    let body = json!({"request_id":input.request_id,"command":input.command});
    let path = format!("{root}/projects/commands");
    let value = rest
        .context
        .native
        .send(Method::POST, &path, repository, Some(&body))
        .await?;
    match value["outcome"].as_str() {
        Some("applied") => Ok(Json(value)),
        Some("rejected") => Err(Failure::invalid(
            value["reason"]
                .as_str()
                .unwrap_or("Project change rejected"),
        )),
        Some("item_conflict" | "request_conflict" | "cancelled") => Err(Failure {
            status: StatusCode::CONFLICT,
            message: "Project item or request changed. Read the current version before editing."
                .into(),
        }),
        _ => Err(super::unavailable()),
    }
}
