use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Path, State},
    http::{Method, header},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use uuid::Uuid;

use super::{CatalogError, Principal, Repository, Server, app};
use crate::{
    RepositoryMember,
    cells::repository::iceberg_compute::{Get, IcebergCompute, Set},
    iceberg::app_failure,
};

pub(super) fn scope(repo: &Repository, issuer: &str) -> String {
    format!(
        "{}-{}-{}-{}",
        repo.id,
        repo.ownership_epoch,
        repo.identity.placement_generation(),
        blake3::hash(issuer.as_bytes())
    )
}

async fn policy(
    server: &Server,
    repo: &Repository,
    key: String,
) -> Result<IcebergCompute, CatalogError> {
    super::read::<Get>(server, repo, key).await
}

pub(in crate::iceberg) async fn allowed(
    server: &Server,
    repo: &Repository,
    current: &app::Membership,
) -> Result<bool, CatalogError> {
    let principal = &current.principal;
    if server.s3.is_none()
        || !current.s3_access
        || !principal.can_read(repo.id)
        || principal.is_public_reader(repo.id)
    {
        return Ok(false);
    }
    if principal.table_query_admin(repo.id) {
        return Ok(true);
    }
    if !(principal.has_browser_session() || principal.is_table_query()) {
        return Ok(false);
    }
    let actor = app::actor(principal).map_err(app_failure)?;
    // A stored grant can never replace direct membership, including on a
    // public repository or when a peer resumes a query after a role change.
    if RepositoryMember::access_for(&current.members, &actor.subject).is_none() {
        return Ok(false);
    }
    let grants = policy(server, repo, scope(repo, &actor.issuer)).await?;
    Ok(grants.subjects.contains(&actor.subject))
}

pub(in crate::iceberg) async fn require(
    server: &Server,
    repo: &Repository,
    principal: &Principal,
) -> Result<Principal, CatalogError> {
    let current = app::membership(server, principal, repo)
        .await
        .map_err(app_failure)?;
    if !allowed(server, repo, &current).await? {
        return Err(CatalogError::Forbidden(
            "Server SQL requires table access and a compute grant from a repository administrator"
                .into(),
        ));
    }
    Ok(current.principal)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::iceberg) struct Update {
    revision: String,
    subject: String,
    grant: bool,
    weight: Option<u8>,
}

pub(in crate::iceberg) async fn manage(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(address): Path<(String, String)>,
    method: Method,
    update: Option<Json<Update>>,
) -> Result<Response, CatalogError> {
    let repo = app::repository(&server, &principal, &address).map_err(app_failure)?;
    let current = app::membership(&server, &principal, &repo)
        .await
        .map_err(app_failure)?;
    let principal = &current.principal;
    if server.s3.is_none()
        || !current.s3_access
        || !principal.has_browser_session()
        || !principal.can_admin(repo.id)
    {
        return Err(CatalogError::Forbidden(
            "Only repository administrators can manage SQL compute".into(),
        ));
    }
    let actor = app::actor(principal).map_err(app_failure)?;
    let key = scope(&repo, &actor.issuer);
    let grants = if method == Method::PUT {
        let Json(change) = update
            .ok_or_else(|| CatalogError::BadRequest("Supply a compute access change".into()))?;
        if change
            .weight
            .is_some_and(|w| !change.grant || !(1..=8).contains(&w))
        {
            return Err(CatalogError::BadRequest(
                "Choose a compute weight between 1 and 8 when granting access".into(),
            ));
        }
        if change.grant && RepositoryMember::access_for(&current.members, &change.subject).is_none()
        {
            return Err(CatalogError::BadRequest(
                "Choose a current direct member".into(),
            ));
        }
        let cell = app::repository_cell(&server, &repo).map_err(app_failure)?;
        let input = (
            key,
            change.revision,
            change.subject,
            change.grant,
            Uuid::now_v7(),
            change.weight,
        );
        app::command_output(
            cell.client
                .command::<Set>(
                    &cell.target,
                    app::mutation_identity().map_err(app_failure)?,
                    input,
                )
                .await,
        )
        .map_err(app_failure)?
        .ok_or_else(|| {
            CatalogError::CommitFailed("Compute access changed. Reload before editing.".into())
        })?
    } else {
        policy(&server, &repo, key).await?
    };
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(grants)).into_response())
}
