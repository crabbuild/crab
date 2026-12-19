//! Fixed, read-only routes for hosted discovery and Git snapshots.
use std::{collections::BTreeMap, sync::Arc};

use axum::{
    Router,
    extract::{Path, Query},
    http::{Method, StatusCode},
    response::Response,
    routing::get,
};

use super::{
    native::{Failure, Outcome, query},
    repository_admin::{changed, missing, require},
    rest::Rest,
};
use crate::{auth::personal_tokens::Scope, server::Server};

type Params = BTreeMap<String, String>;

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route("/api/v3/crab/status", get(status))
        .route("/api/v3/crab/search/{resource}", get(search))
        .route(
            "/api/v3/crab/repos/{owner}/{repo}/browse/{resource}",
            get(browse),
        )
}

async fn status(rest: Rest, Query(params): Query<Params>) -> Outcome<Response> {
    require(&rest, Scope::Repo)?;
    read(&rest, "/api/personal-work", params, None).await
}

async fn search(
    rest: Rest,
    Path(resource): Path<String>,
    Query(mut params): Query<Params>,
) -> Outcome<Response> {
    require(&rest, Scope::Repo)?;
    let path = match resource.as_str() {
        "repos" => {
            // An absent search would select the unpaged repository inventory.
            params.entry("q".into()).or_default();
            "/api/repos"
        }
        "code" => "/api/code-search",
        "issues" | "prs" => {
            let kind = if resource == "issues" {
                "issue"
            } else {
                "pull"
            };
            params.insert("kind".into(), kind.into());
            "/api/discussion-search"
        }
        _ => return Err(Failure::invalid("Unsupported search")),
    };
    read(&rest, path, params, None).await
}

async fn browse(
    rest: Rest,
    Path((owner, repo, resource)): Path<(String, String, String)>,
    Query(params): Query<Params>,
) -> Outcome<Response> {
    require(&rest, Scope::Repo)?;
    // The HTTP boundary has already scoped this principal to the exact
    // repository. Catalog listings also read unrelated shards and settings.
    let server = &rest.context.server;
    let principal = rest.context.principal();
    let key = (owner, repo);
    let target = crate::app::repository(server, principal, &key).map_err(|_| missing())?;
    let allowed: &[&str] = match resource.as_str() {
        "tree" => &["rev", "path", "path_hex", "cursor", "limit"],
        "blob" => &["rev", "path", "path_hex"],
        // Use the native commit-pinned stream. Browser CDN redirects and
        // arbitrary object IDs must remain unavailable to bearer clients.
        "crab-content" | "lfs-content" => &["rev", "path_hex"],
        "code-search" => &[
            "q",
            "kind",
            "case_sensitive",
            "path",
            "rev",
            "cursor",
            "limit",
        ],
        _ => return Err(Failure::invalid("Unsupported repository read")),
    };
    if params.keys().any(|key| !allowed.contains(&key.as_str())) {
        return Err(Failure::invalid("Unsupported repository read parameter"));
    }
    let path = format!("/api/repos/{}/{}/{resource}", key.0, key.1);
    let response = read(&rest, &path, params, Some(target.id)).await?;
    // The repository or its grants could change during a long snapshot read.
    let current = server.repositories.get(&key).ok_or_else(missing)?;
    if current.id != target.id {
        return Err(changed());
    }
    crate::app::membership(server, principal, &current)
        .await
        .map_err(|error| match error {
            crate::app::Error::NotFound => missing(),
            _ => super::unavailable(),
        })?;
    Ok(response)
}

async fn read(
    rest: &Rest,
    path: &str,
    params: Params,
    repository: Option<uuid::Uuid>,
) -> Outcome<Response> {
    let pairs: Vec<_> = params
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let path = format!("{path}?{}", query(&pairs));
    let response = rest
        .context
        .native
        .dispatch(Method::GET, &path, repository, None)
        .await?;
    let status = response.status();
    match status {
        StatusCode::OK | StatusCode::ACCEPTED => Ok(response),
        _ => Err(Failure {
            status,
            message: "Check access, search filters and the current cursor.".into(),
        }),
    }
}
