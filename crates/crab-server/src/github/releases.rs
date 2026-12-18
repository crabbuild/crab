//! Token-authenticated releases. Native handlers own publication and asset receipts.
use std::{collections::BTreeMap, sync::Arc};

use axum::{
    Json, Router,
    extract::{Path, Query, Request},
    http::Method,
    response::Response,
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{
    native::{Failure, Outcome, query},
    repository_admin::{Target, changed},
    rest::Rest,
};
use crate::server::Server;

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new().nest(
        "/api/v3/crab/repos/{owner}/{repo}",
        Router::new()
            .route("/releases", get(read).post(transfer))
            .route("/releases/target", get(target))
            .route(
                "/releases/{number}",
                get(read).patch(transfer).delete(transfer),
            )
            .route("/releases/{number}/assets", post(transfer))
            .route(
                "/releases/{number}/assets/{asset}",
                get(transfer).delete(transfer),
            ),
    )
}

#[derive(Deserialize)]
struct Address {
    owner: String,
    repo: String,
    number: Option<u64>,
    asset: Option<Uuid>,
}

impl Address {
    async fn lookup(&self, rest: &Rest) -> Outcome<Target> {
        Target::lookup(rest, &self.owner, &self.repo).await
    }

    async fn metadata(&self, rest: &Rest, target: Target, suffix: &str) -> Outcome<Json<Value>> {
        let path = format!("/api/repos/{}/{suffix}", target.name);
        let mut value = rest
            .context
            .native
            .send(Method::GET, &path, Some(target.id), None)
            .await?;
        if !value.is_object() {
            return Err(super::unavailable());
        }
        if self.lookup(rest).await?.id != target.id {
            return Err(changed());
        }
        value["repository_id"] = json!(target.id);
        Ok(Json(value))
    }
}

type Params = BTreeMap<String, String>;

fn encode(params: &Params) -> String {
    query(
        &params
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect::<Vec<_>>(),
    )
}

async fn target(
    rest: Rest,
    Path(address): Path<Address>,
    Query(mut params): Query<Params>,
) -> Outcome<Json<Value>> {
    if params.iter().any(|(key, _)| key != "rev") {
        return Err(Failure::invalid("Choose a revision"));
    }
    // Resolve the exact visible commit and the repository guard together.
    params.insert("limit".into(), "1".into());
    let repo = address.lookup(&rest).await?;
    let Json(tree) = address
        .metadata(&rest, repo, &format!("tree?{}", encode(&params)))
        .await?;
    Ok(Json(
        json!({"repository_id": tree["repository_id"], "commit": tree["commit"]}),
    ))
}

async fn read(
    rest: Rest,
    Path(address): Path<Address>,
    Query(params): Query<Params>,
) -> Outcome<Json<Value>> {
    let suffix = if let Some(number) = address.number {
        format!("releases/{number}")
    } else if let Some(tag) = params.get("tag") {
        crab_git::validate_push_refname(&format!("refs/tags/{tag}"))
            .map_err(|_| Failure::invalid("Invalid tag"))?;
        let encoded: String = url::form_urlencoded::byte_serialize(tag.as_bytes()).collect();
        format!("releases/tag/{encoded}")
    } else {
        format!("releases?{}", encode(&params))
    };
    let repo = address.lookup(&rest).await?;
    address.metadata(&rest, repo, &suffix).await
}

async fn transfer(
    rest: Rest,
    Path(address): Path<Address>,
    Query(mut params): Query<Params>,
    request: Request,
) -> Outcome<Response> {
    let repo = address.lookup(&rest).await?;
    let id = params
        .remove("repository_id")
        .and_then(|v| Uuid::parse_str(&v).ok());
    if id != Some(repo.id) {
        return Err(changed());
    }
    let (parts, body) = request.into_parts();
    let suffix = match (address.number, address.asset) {
        (Some(n), Some(id)) => format!("/{n}/assets/{id}"),
        (Some(n), None) if parts.method == Method::POST => {
            format!("/{n}/assets?{}", encode(&params))
        }
        (Some(n), None) => format!("/{n}"),
        _ => String::new(),
    };
    let path = format!("/api/repos/{}/releases{suffix}", repo.name);
    rest.context
        .native
        .stream(parts.method, &path, repo.id, &parts.headers, body)
        .await
}
