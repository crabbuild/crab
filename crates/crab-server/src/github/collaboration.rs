//! Repository-scoped previews and writes for hosted issues and pull requests.
use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, Query},
    http::Method,
    routing::get,
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    native::{Failure, Native, Outcome, query},
    repository_admin::{Change, Target, changed},
    rest::Rest,
};
use crate::server::Server;

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route(
            "/api/v3/crab/repos/{owner}/{repo}/{kind}/{number}/{operation}",
            get(preview).post(submit),
        )
        .layer(DefaultBodyLimit::max(128 * 1024))
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Kind {
    Issues,
    Pulls,
    UpstreamPulls,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Operation {
    Lock,
    Pins,
    Develop,
    Transfer,
    Base,
    UpdateBranch,
    Reviewers,
    Inline,
    PendingReview,
    SubmitReview,
    AutoMerge,
    DisableAutoMerge,
}

#[derive(Deserialize)]
struct Address {
    owner: String,
    repo: String,
    kind: Kind,
    number: u64,
    operation: Operation,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Options {
    branch: Option<String>,
    after: Option<String>,
    destination: Option<String>,
}

impl Address {
    // Use the same allowlist for previews and mutations. Never interpolate a
    // client-supplied operation, method or path into the native router.
    fn route(&self, target: &Target) -> Outcome<(Method, String)> {
        use Kind::{Issues, Pulls, UpstreamPulls};
        use Operation::{
            AutoMerge, Base, Develop, DisableAutoMerge, Inline, Lock, PendingReview, Pins,
            Reviewers, SubmitReview, Transfer, UpdateBranch,
        };
        let root = format!("/api/repos/{}", target.name);
        let n = self.number;
        if n == 0 || n >= crate::app::MAX_NUMBER {
            return Err(Failure::invalid("Invalid discussion number"));
        }
        Ok(match (self.kind, self.operation) {
            (Issues, Lock) => (Method::PUT, format!("{root}/issues/{n}/lock")),
            (Issues, Pins) => (Method::PUT, format!("{root}/issues/pins")),
            (Issues, Develop) => (
                Method::POST,
                format!("{root}/issues/{n}/development-branches"),
            ),
            (Issues, Transfer) => (Method::POST, format!("{root}/issues/{n}/transfer")),
            (Pulls, Lock) => (Method::PUT, format!("{root}/pulls/{n}/lock")),
            (Pulls, Base) => (Method::POST, format!("{root}/pulls/{n}/base")),
            (Pulls, UpdateBranch) => (Method::POST, format!("{root}/pulls/{n}/update-branch")),
            (UpstreamPulls, UpdateBranch) => (
                Method::POST,
                format!("{root}/upstream-pulls/{n}/update-branch"),
            ),
            (Pulls, Reviewers) => (Method::PUT, format!("{root}/pulls/{n}/review-requests")),
            (Pulls, Inline) => (Method::POST, format!("{root}/pulls/{n}/threads")),
            (Pulls, PendingReview) => (Method::PUT, format!("{root}/pulls/{n}/pending-review")),
            (Pulls, SubmitReview) => (
                Method::POST,
                format!("{root}/pulls/{n}/pending-review/submit"),
            ),
            (Pulls, AutoMerge) => (Method::PUT, format!("{root}/pulls/{n}/auto-merge")),
            (Pulls, DisableAutoMerge) => (Method::DELETE, format!("{root}/pulls/{n}/auto-merge")),
            _ => return Err(Failure::invalid("Unsupported discussion operation")),
        })
    }
}

async fn branch(native: &Native, target: &Target, name: Option<&str>) -> Outcome<Value> {
    let path = format!("/api/repos/{}/refs", target.name);
    let refs = native
        .send(Method::GET, &path, Some(target.id), None)
        .await?;
    let entry = if let Some(name) = name {
        let reference = format!("refs/heads/{name}");
        refs["refs"]
            .as_array()
            .and_then(|refs| refs.iter().find(|r| r["name"] == reference))
    } else {
        Some(&refs["head"])
    };
    let entry = entry
        .filter(|r| r["oid"].is_string() && r["name"].is_string())
        .ok_or_else(|| Failure::invalid("Branch has no commit"))?;
    Ok(json!({"name":entry["name"],"oid":entry["oid"]}))
}

async fn preview(
    rest: Rest,
    Path(address): Path<Address>,
    Query(options): Query<Options>,
) -> Outcome<Json<Value>> {
    let target = Target::lookup(&rest, &address.owner, &address.repo).await?;
    let (_, path) = address.route(&target)?;
    let native = &rest.context.native;
    let read = async |path: &str| native.send(Method::GET, path, Some(target.id), None).await;
    let number = address.number;
    let root = format!("/api/repos/{}", target.name);
    let pull = format!("{root}/pulls/{number}");
    let data = match address.operation {
        Operation::Develop => {
            let path = format!("{root}/issues/{number}/links?include_branches=true");
            let links = read(&path).await?;
            let source = branch(native, &target, options.branch.as_deref()).await?;
            json!({"branches":links["branches"],"source":source})
        }
        Operation::Transfer => {
            let issue = read(&format!("{root}/issues/{number}")).await?;
            if let Some(transfer) = issue.get("transfer") {
                json!({"transfer":transfer})
            } else {
                let destination = if let Some(name) = options.destination {
                    let filter = query(&[("q", &name)]);
                    let choices = read(&format!("{path}?{filter}")).await?;
                    choices
                        .as_array()
                        .and_then(|list| {
                            list.iter()
                                .find(|item| item["owner"] == address.owner && item["name"] == name)
                        })
                        .cloned()
                        .ok_or_else(|| Failure::invalid("No eligible destination"))?
                } else {
                    Value::Null
                };
                json!({"version":issue["version"], "destination":destination})
            }
        }
        Operation::Reviewers => {
            let mut path = format!("{root}/pulls/{number}/reviewers");
            if let Some(after) = options.after {
                path.push('?');
                path.push_str(&query(&[("after", &after)]));
            }
            read(&path).await?
        }
        Operation::Lock
        | Operation::Pins
        | Operation::UpdateBranch
        | Operation::DisableAutoMerge => read(&path).await?,
        Operation::Inline | Operation::PendingReview => {
            // Inline anchors use the merge base of the diff. The current base
            // branch tip can be ahead of it even on a valid open pull.
            let tips = read(&format!("{pull}/threads/navigation")).await?;
            let mut view = json!({"base_oid":tips["base_oid"],"head_oid":tips["head_oid"]});
            if matches!(address.operation, Operation::PendingReview) {
                view["pending"] = read(&path).await?;
            }
            view
        }
        Operation::Base => {
            let name = options
                .branch
                .as_deref()
                .ok_or_else(|| Failure::invalid("Missing new base"))?;
            let current = read(&pull).await?;
            let base = branch(native, &target, Some(name)).await?;
            json!({"version":current["version"],"head_oid":current["head_oid"],"base":base})
        }
        Operation::SubmitReview => {
            let current = read(&pull).await?;
            let pending = read(&format!("{pull}/pending-review")).await?;
            json!({"pending":pending,"head_oid":current["head_oid"],"base_revision":current["base_revision"]})
        }
        Operation::AutoMerge => {
            let current = read(&pull).await?;
            let settings = read(&path).await?;
            json!({"version":current["version"], "base_oid":current["base_oid"],
                "head_oid":current["head_oid"], "auto_merge":settings})
        }
    };
    Ok(target.response(data))
}

async fn submit(
    rest: Rest,
    Path(address): Path<Address>,
    Json(change): Json<Change>,
) -> Outcome<Json<Value>> {
    let target = Target::lookup(&rest, &address.owner, &address.repo).await?;
    if target.id != change.repository_id {
        return Err(changed());
    }
    let (method, path) = address.route(&target)?;
    let result = rest
        .context
        .native
        .send(method, &path, Some(target.id), Some(&change.input))
        .await?;
    Ok(target.response(result))
}
