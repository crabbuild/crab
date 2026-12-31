//! Versioned repository operations that need stronger preconditions than GitHub REST.
use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, Query},
    http::{Method, StatusCode},
    routing::get,
};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{
    ids::NodeId,
    native::{Failure, Outcome, query},
    rest::Rest,
};
use crate::{auth::personal_tokens::Scope, git::templates, server::Server};

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route("/api/v3/crab/templates/{kind}", get(catalog))
        .route("/api/v3/crab/templates/{kind}/{key}", get(template))
        .route(
            "/api/v3/crab/repos/{owner}/{repo}/{operation}",
            get(preview).post(submit),
        )
        .route("/api/v3/crab/forks/{job}", get(fork_status))
        .layer(DefaultBodyLimit::max(8192))
}

pub(super) fn missing() -> Failure {
    Failure {
        status: StatusCode::NOT_FOUND,
        message: "Not Found".into(),
    }
}

pub(super) fn changed() -> Failure {
    Failure {
        status: StatusCode::CONFLICT,
        message: "Repository changed. Review the current state.".into(),
    }
}

pub(super) fn require(rest: &Rest, scope: Scope) -> Outcome<()> {
    if !rest
        .context
        .principal()
        .personal_token()
        .is_some_and(|token| token.has(scope))
    {
        return Err(Failure {
            status: StatusCode::FORBIDDEN,
            message: format!("Requires {} scope", scope.as_str()),
        });
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Gitignore,
    License,
}

async fn catalog(Path(kind): Path<Kind>) -> Json<Vec<&'static str>> {
    Json(match kind {
        Kind::Gitignore => templates::gitignore_names().collect(),
        Kind::License => templates::license_names().collect(),
    })
}

async fn template(Path((kind, key)): Path<(Kind, String)>) -> Outcome<Json<Value>> {
    let body = match kind {
        Kind::Gitignore => templates::gitignore_content(&key).map(str::to_owned),
        Kind::License => templates::license_content(
            &key,
            templates::utc_year(super::now_seconds()),
            "Contributors",
        ),
    }
    .ok_or_else(missing)?;
    Ok(Json(json!({"name":key,"body":body})))
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Operation {
    Description,
    Attributes,
    Topics,
    Name,
    Archive,
    Deletion,
    Fork,
    Sync,
}

pub(super) struct Target {
    pub(super) id: Uuid,
    pub(super) name: String,
    row: Value,
}

impl Target {
    async fn resolve(rest: &Rest, owner: &str, name: &str, operation: Operation) -> Outcome<Self> {
        if matches!(operation, Operation::Deletion) {
            require(rest, Scope::DeleteRepo)?;
        }
        Self::lookup(rest, owner, name).await
    }

    pub(super) async fn lookup(rest: &Rest, owner: &str, name: &str) -> Outcome<Self> {
        require(rest, Scope::Repo)?;
        // Resolve an exact, authorized catalog row. Unlike browsing, a write
        // must never follow a moved address or accept an alias.
        let filter = query(&[("owner", owner), ("name", name)]);
        let view = rest
            .context
            .native
            .get(&format!("/api/repos?{filter}"))
            .await?;
        let row = view["repositories"]
            .as_array()
            .and_then(|rows| rows.first())
            .cloned()
            .ok_or_else(missing)?;
        if row["owner"] != owner || row["name"] != name {
            return Err(missing());
        }
        let id = row["id"]
            .as_str()
            .and_then(|id| Uuid::parse_str(id).ok())
            .ok_or_else(missing)?;
        Ok(Self {
            id,
            name: format!("{owner}/{name}"),
            row,
        })
    }

    fn path(&self, op: Operation) -> String {
        let field = match op {
            Operation::Description => "description",
            Operation::Attributes => "attributes",
            Operation::Topics => "topics",
            Operation::Name => "name",
            Operation::Deletion => "deletion",
            Operation::Archive => return format!("/api/repos/{}/settings/archive", self.name),
            Operation::Fork => return format!("/api/repos/{}/forks", self.name),
            Operation::Sync => return format!("/api/repos/{}/fork-sync", self.name),
        };
        format!("/api/repositories/{}/{field}", self.id)
    }

    pub(super) fn response(&self, data: Value) -> Json<Value> {
        Json(json!({"repository_id": self.id, "name":self.name, "data":data}))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Preview {
    branch: Option<String>,
}

async fn preview(
    rest: Rest,
    Path((owner, name, op)): Path<(String, String, Operation)>,
    Query(input): Query<Preview>,
) -> Outcome<Json<Value>> {
    let target = Target::resolve(&rest, &owner, &name, op).await?;
    let native = &rest.context.native;
    let row = &target.row;
    let data = match op {
        Operation::Archive if row["can_admin"] == true => {
            json!({"version":row["archive_version"], "archived":row["archived"]})
        }
        Operation::Fork if row["can_fork"] == true => {
            let path = format!("/api/repos/{}/refs", target.name);
            let refs = native
                .send(Method::GET, &path, Some(target.id), None)
                .await?;
            let head = &refs["head"];
            if head["oid"].as_str().is_none() || head["name"].as_str().is_none() {
                return Err(Failure::invalid(
                    "A fork requires an upstream default branch",
                ));
            }
            json!({"visibility":row["visibility"],"branch":head["name"],"upstream_oid":head["oid"]})
        }
        Operation::Archive | Operation::Fork => return Err(missing()),
        Operation::Sync => {
            let branch = input
                .branch
                .ok_or_else(|| Failure::invalid("Branch required"))?;
            let path = format!("{}?{}", target.path(op), query(&[("branch", &branch)]));
            native
                .send(Method::GET, &path, Some(target.id), None)
                .await?
        }
        _ => native.get(&target.path(op)).await?,
    };
    Ok(target.response(data))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Change {
    pub(super) repository_id: Uuid,
    pub(super) input: Value,
}

async fn submit(
    rest: Rest,
    Path((owner, name, op)): Path<(String, String, Operation)>,
    Json(change): Json<Change>,
) -> Outcome<Json<Value>> {
    let target = Target::resolve(&rest, &owner, &name, op).await?;
    if target.id != change.repository_id {
        return Err(changed());
    }
    let mut input = change.input;
    let method = match op {
        Operation::Deletion => Method::DELETE,
        Operation::Sync => Method::POST,
        Operation::Fork => {
            let args: Fork = serde_json::from_value(input)
                .map_err(|_| Failure::invalid("Invalid fork request"))?;
            let organization = match args.organization {
                None => None,
                Some(login) => {
                    let data = rest
                        .graphql(
                            "query($login: String!) { organization(login: $login) { id } }",
                            json!({"login":login}),
                        )
                        .await?;
                    let Some(NodeId::Organization(id)) =
                        data["organization"]["id"].as_str().and_then(NodeId::decode)
                    else {
                        return Err(missing());
                    };
                    Some(id)
                }
            };
            input = json!({"name":args.name, "fork_head":args.fork_head, "request_id":args.request_id, "default_branch_only":args.default_branch_only, "organization":organization,
                "destination":if organization.is_some() {"organization"} else {"personal"}});
            Method::POST
        }
        _ => Method::PUT,
    };
    let mut result = rest
        .context
        .native
        .send(method, &target.path(op), Some(target.id), Some(&input))
        .await?;
    if matches!(op, Operation::Fork) {
        result = job_view(&result, target.id, input["organization"].clone())?;
    }
    Ok(target.response(result))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fork {
    fork_head: crate::git_import::ForkHead,
    request_id: Uuid,
    name: String,
    organization: Option<String>,
    #[serde(default)]
    default_branch_only: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Job {
    source: Uuid,
    organization: Option<Uuid>,
}

async fn fork_status(
    rest: Rest,
    Path(id): Path<Uuid>,
    Query(job): Query<Job>,
) -> Outcome<Json<Value>> {
    require(&rest, Scope::Repo)?;
    let path = match job.organization {
        Some(org) => format!("/api/organizations/{org}/repositories/imports/git/{id}"),
        None => format!("/api/imports/git/{id}"),
    };
    let result = rest.context.native.get(&path).await?;
    Ok(Json(job_view(
        &result,
        job.source,
        json!(job.organization),
    )?))
}

fn job_view(job: &Value, source: Uuid, organization: Value) -> Outcome<Value> {
    if job["fork_source"] != json!(source) {
        return Err(missing());
    }
    Ok(
        json!({"id":job["id"],"state":job["state"],"owner":job["owner"],"name":job["name"],"organization":organization}),
    )
}
