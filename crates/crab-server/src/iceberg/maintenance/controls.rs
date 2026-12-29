//! Table policies and built-in quality monitoring share the repository owner's maintenance loop.
use super::{Catalog, CatalogError, Principal, Repository, Server, TableName, app, compact, scope};
use crate::{
    cells::repository::iceberg_controls::{
        Change, IcebergCheck, IcebergPolicy, Inspect, Monitors, Outcome, Run, Update,
    },
    iceberg::{app_failure, browser::namespace, query, writable},
};
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use std::{sync::Arc, time::Duration};
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Target {
    id: Uuid,
}

fn response(value: impl Serialize) -> Response {
    (
        [(axum::http::header::CACHE_CONTROL, "no-store")],
        Json(value),
    )
        .into_response()
}

pub(super) async fn monitors(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(address): Path<(String, String)>,
) -> Result<Response, CatalogError> {
    let repo = app::repository(&server, &principal, &address).map_err(app_failure)?;
    query::access::require(&server, &repo, &principal).await?;
    let mut views = query::read::<Monitors>(&server, &repo, scope(&repo)).await?;
    let current = query::access::require(&server, &repo, &principal).await?;
    if !current.can_admin(repo.id) {
        views.retain(|(_, view)| view.policy.share_results);
    }
    Ok(response(views))
}

pub(super) async fn status(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(address): Path<(String, String)>,
    Query(target): Query<Target>,
) -> Result<Response, CatalogError> {
    let repo = app::repository(&server, &principal, &address).map_err(app_failure)?;
    query::access::require(&server, &repo, &principal).await?;
    let mut view = query::read::<Inspect>(&server, &repo, (scope(&repo), target.id)).await?;
    let current = query::access::require(&server, &repo, &principal).await?;
    if !current.can_admin(repo.id) {
        view.audit.clear();
        if !view.policy.share_results {
            view.history.clear();
            view.policy.rule = None;
            view.next_ms = None;
            view.running_until_ms = None;
        }
    }
    Ok(response(view))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Settings {
    revision: Uuid,
    policy: IcebergPolicy,
    rev: String,
    namespace: String,
    table: String,
}

async fn commit(
    catalog: &Catalog,
    id: Uuid,
    folder: &str,
    table: &str,
    scheduled_column: Option<&str>,
) -> Result<String, CatalogError> {
    let name = TableName::new(namespace(folder)?, table)?;
    let _permit = catalog.server.iceberg.admit()?;
    let reader = catalog.read().await?;
    let result = async {
        reader.namespace(&name.namespace).await?;
        let pointer = reader.table(&name).await?;
        if pointer.table_uuid != id {
            return Err(
                CatalogError::CommitFailed("The selected table has been replaced".into()).into(),
            );
        }
        // A schema-only commit can rename a column without advancing the snapshot.
        // Validate the current schema on the same Git read as the UUID check.
        if let Some(column) = scheduled_column {
            let metadata = catalog.metadata(&pointer).await?;
            let present = metadata
                .schemas
                .iter()
                .find(|schema| schema["schema-id"] == metadata.current_schema_id)
                .and_then(|schema| schema["fields"].as_array())
                .is_some_and(|fields| fields.iter().any(|field| field["name"] == column));
            if !present {
                return Err(CatalogError::BadRequest(
                    "The scheduled column is missing on this branch. Refresh the branch and select a current column.".into(),
                ).into());
            }
        }
        Ok(reader.snapshot.commit_oid().to_string())
    }
    .await;
    reader.finish(result).await
}

fn validate(request: &Settings) -> Result<(), CatalogError> {
    let policy = &request.policy;
    if policy.owner.len() > 128
        || policy.owner.chars().any(char::is_control)
        || !matches!(
            policy.classification.as_str(),
            "internal" | "confidential" | "restricted"
        )
        || serde_json::to_vec(policy).map_or(true, |bytes| bytes.len() > 2048)
    {
        return Err(CatalogError::BadRequest(
            "Check the owner, classification and policy size".into(),
        ));
    }
    if let Some(rule) = &policy.rule
        && (rule.namespace != request.namespace
            || rule.table != request.table
            || rule.reference != request.rev
            || !rule.reference.starts_with("refs/heads/")
            || rule.column.trim().is_empty()
            || rule.column.len() > 256
            || rule.column.chars().any(char::is_control)
            || !matches!(rule.hours, 1 | 24 | 168)
            || rule.min_rows > 9_007_199_254_740_991
            || !(0.0..=100.0).contains(&rule.max_null_percent))
    {
        return Err(CatalogError::BadRequest(
            "Choose a branch, column, valid thresholds and an hourly, daily or weekly interval"
                .into(),
        ));
    }
    Ok(())
}

async fn change(
    server: &Server,
    repo: &Repository,
    id: Uuid,
    update: Update,
) -> app::Result<Outcome> {
    let cell = app::repository_cell(server, repo)?;
    app::command_output(
        cell.client
            .command::<Change>(
                &cell.target,
                app::mutation_identity()?,
                (scope(repo), id, update, Uuid::now_v7()),
            )
            .await,
    )
}

pub(super) async fn configure(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(address): Path<(String, String)>,
    Query(target): Query<Target>,
    Json(request): Json<Settings>,
) -> Result<Response, CatalogError> {
    let repo = app::repository(&server, &principal, &address).map_err(app_failure)?;
    let principal = query::access::require(&server, &repo, &principal).await?;
    if !principal.can_admin(repo.id) {
        return Err(CatalogError::Forbidden(
            "Only repository administrators may change table policies".into(),
        ));
    }
    let actor = app::actor(&principal).map_err(app_failure)?;
    validate(&request)?;
    let (reference, _) = crab_s3_gateway::namespace::resolve_reference(&request.rev)
        .map_err(|_| CatalogError::BadRequest("Choose a valid Git revision".into()))?;
    let catalog = Catalog {
        server: server.clone(),
        repository: repo.clone(),
        principal,
        reference,
    };
    let column = request
        .policy
        .rule
        .as_ref()
        .map(|rule| rule.column.as_str());
    commit(
        &catalog,
        target.id,
        &request.namespace,
        &request.table,
        column,
    )
    .await?;
    writable(&server, &catalog.principal, &repo).await?;
    let update = Update::Save {
        revision: request.revision,
        actor,
        policy: request.policy,
    };
    match change(&server, &repo, target.id, update)
        .await
        .map_err(app_failure)?
    {
        Outcome::Saved => Ok(response(true)),
        Outcome::Full => Err(CatalogError::BadRequest(
            "A repository can monitor up to 64 tables".into(),
        )),
        _ => Err(CatalogError::CommitFailed(
            "Settings changed. Refresh before editing again.".into(),
        )),
    }
}

pub(super) async fn run(server: &Arc<Server>, repo: &Arc<Repository>, id: Uuid) -> app::Result<()> {
    let Outcome::Claimed(run) = change(server, repo, id, Update::Claim).await? else {
        return Ok(());
    };
    let lease = run.lease;
    let mut check = IcebergCheck::default();
    let result = tokio::time::timeout(
        Duration::from_secs(90),
        evaluate(server, repo, *run, &mut check),
    )
    .await;
    match result {
        Err(_) => check
            .alerts
            .push("Check timed out. Review SQL capacity.".into()),
        Ok(Err(message)) => check.alerts.push(message.into()),
        Ok(Ok(())) => {}
    }
    change(server, repo, id, Update::Finish { lease, check }).await?;
    Ok(())
}

async fn evaluate(
    server: &Arc<Server>,
    repo: &Arc<Repository>,
    run: Run,
    check: &mut IcebergCheck,
) -> Result<(), &'static str> {
    let actor = Principal::table_query(repo.id, run.actor);
    let denied = "Unable to verify administrator access. Review the schedule.";
    let principal = query::access::require(server, repo, &actor)
        .await
        .map_err(|_| denied)?;
    if !principal.table_query_admin(repo.id) {
        return Err(denied);
    }
    let rule = run.rule;
    let catalog = Catalog {
        server: server.clone(),
        repository: repo.clone(),
        principal,
        reference: rule.reference.clone(),
    };
    // The SQL planner already binds the column at this exact commit. Avoid a
    // second metadata GET on every scheduled run.
    let rev = commit(&catalog, run.id, &rule.namespace, &rule.table, None)
        .await
        .map_err(|_| "Cannot open the original table. Check the branch and table identity.")?;
    check.commit = Some(rev.clone());
    query::monitor::execute(catalog, rev, &rule, check).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Selection {
    rev: String,
    namespace: String,
    table: String,
    snapshot: Option<i64>,
}

pub(super) async fn optimization(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(address): Path<(String, String)>,
    Query(selection): Query<Selection>,
) -> Result<Response, CatalogError> {
    let repo = app::repository(&server, &principal, &address).map_err(app_failure)?;
    let principal = query::access::require(&server, &repo, &principal).await?;
    let _permit = server.iceberg.admit()?;
    let reference = selection.rev;
    if reference.len() != 40 || !reference.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(CatalogError::BadRequest(
            "Choose a full Git commit ID".into(),
        ));
    }
    let name = TableName::new(namespace(&selection.namespace)?, &selection.table)?;
    let catalog = Catalog {
        server,
        repository: repo,
        principal,
        reference,
    };
    let reader = catalog.read().await?;
    let result = async {
        reader.namespace(&name.namespace).await?;
        let pointer = reader.table(&name).await?;
        let metadata = catalog.metadata(&pointer).await?;
        Ok(metadata)
    }
    .await;
    let metadata = reader.finish(result).await?;
    let report = compact::inspect(&catalog.repository, &metadata, selection.snapshot).await?;
    query::authorize(&catalog).await?;
    Ok(response(report))
}
