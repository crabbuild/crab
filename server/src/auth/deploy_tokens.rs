use std::sync::Arc;

use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, Path, State},
    middleware,
    routing::get,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{Principal, key};
use crate::{
    app::{self, Error, Result},
    cells::repository::deploy_tokens as stored,
    repository::Repository,
    server::Server,
};

const PREFIX: &str = "crab_deploy_";

pub(super) fn recognizes(password: &str) -> bool {
    password.starts_with(PREFIX)
}

pub(super) async fn verify(server: &Server, password: &str) -> Result<Option<Principal>> {
    let parsed = (|| {
        let address = password.strip_prefix(PREFIX)?;
        let (repository, tail) = address.split_once('.')?;
        let (id, secret) = tail.split_once('.')?;
        let repository = Uuid::parse_str(repository).ok()?;
        let id = Uuid::parse_str(id).ok()?;
        blake3::Hash::from_hex(secret).ok()?;
        if repository.is_nil() || id.is_nil() {
            return None;
        }
        Some((
            repository,
            stored::Proof {
                id,
                digest: key(password),
            },
        ))
    })();
    let Some((repository, proof)) = parsed else {
        return Ok(None);
    };
    let Some(expires_at) = verification(server, repository, proof.clone()).await? else {
        return Ok(None);
    };
    Ok(Some(Principal::deploy(Credential {
        repository,
        proof,
        expires_at,
    })))
}

async fn verification(
    server: &Server,
    repository: Uuid,
    proof: stored::Proof,
) -> Result<Option<u64>> {
    let Some(repo) = server.repositories.by_id(repository) else {
        return Ok(None);
    };
    let cell = app::repository_cell(server, &repo)?;
    match cell
        .client
        .query::<stored::Verify>(cell.target, None, proof)
        .await
    {
        Ok(result) => Ok(result.output),
        Err(crate::cells::Error::NotInitialized | crate::cells::Error::AccessDenied) => Ok(None),
        Err(error) => Err(Error::Cell(error)),
    }
}

pub(crate) struct Credential {
    pub(super) repository: Uuid,
    proof: stored::Proof,
    pub(super) expires_at: u64,
}

impl Credential {
    pub(crate) async fn authorize(&self, server: &Server, repository: Uuid) -> Result<()> {
        // Retain the admitted proof so a membership refresh observes revocation
        // and never adopts a replacement record with a different expiry.
        if repository != self.repository
            || verification(server, repository, self.proof.clone()).await? != Some(self.expires_at)
        {
            return Err(Error::NotFound);
        }
        Ok(())
    }
}

pub(crate) fn routes(server: Arc<Server>) -> Router<Arc<Server>> {
    Router::new()
        .route(
            "/api/repos/{owner}/{name}/settings/deploy-tokens",
            get(list).post(change).layer(DefaultBodyLimit::max(2048)),
        )
        .route_layer(middleware::from_fn_with_state(server, app::admit))
}

async fn admin(
    server: &Server,
    principal: &Principal,
    key: &(String, String),
) -> Result<Arc<Repository>> {
    let repo = app::repository(server, principal, key)?;
    // Issuing repository credentials needs an interactive session.
    if !principal.has_browser_session()
        || !app::membership(server, principal, &repo)
            .await?
            .principal
            .can_admin(repo.id)
    {
        return Err(Error::NotFound);
    }
    Ok(repo)
}

async fn list(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(key): Path<(String, String)>,
) -> Result<Json<stored::Snapshot>> {
    let repo = admin(&server, &principal, &key).await?;
    let cell = app::repository_cell(&server, &repo)?;
    let result = app::query_output(
        cell.client
            .query::<stored::List>(cell.target, None, ())
            .await,
    )?;
    if !app::membership(&server, &principal, &repo)
        .await?
        .principal
        .can_admin(repo.id)
    {
        return Err(Error::NotFound);
    }
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    expected_version: u64,
    edit: Edit,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Edit {
    Create { name: String, days: u16 },
    Revoke { id: Uuid },
}

#[derive(Serialize)]
struct Changed {
    token: Option<String>,
}

async fn change(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(address): Path<(String, String)>,
    Json(input): Json<Input>,
) -> Result<Json<Changed>> {
    let repo = admin(&server, &principal, &address).await?;
    let cell = app::repository_cell(&server, &repo)?;
    let session = principal.user_session().ok_or(Error::SessionRequired)?;
    server
        .auth
        .as_ref()
        .ok_or(Error::SessionRequired)?
        .verified_account_revision(session)
        .await
        .ok_or(Error::SessionRequired)?;
    let sign_in_id = session.sign_in_id;
    let (edit, token) = match input.edit {
        Edit::Create { name, days } => {
            let id = Uuid::now_v7();
            let secret = blake3::Hash::from_bytes(rand::random());
            let token = format!("{PREFIX}{}.{id}.{secret}", repo.id);
            (
                stored::Edit::Create {
                    proof: stored::Proof {
                        id,
                        digest: key(&token),
                    },
                    name: name.trim().to_owned(),
                    days,
                    creator: (&app::actor(&principal)?).into(),
                },
                Some(token),
            )
        }
        Edit::Revoke { id } => (stored::Edit::Revoke { id }, None),
    };
    let saved = app::command_output(
        cell.client
            .command::<stored::Change>(
                cell.target,
                app::mutation_identity()?,
                stored::Input {
                    expected_version: input.expected_version,
                    sign_in_id,
                    edit,
                },
            )
            .await,
    )?;
    match saved {
        stored::Outcome::Saved => Ok(Json(Changed { token })),
        stored::Outcome::Stale => Err(Error::PageChanged),
        stored::Outcome::Archived => Err(Error::Archived),
        stored::Outcome::AuditPending => Err(Error::IdentityAuthority(Box::new(
            super::AuthError::AuditPending,
        ))),
        stored::Outcome::Full => Err(Error::Invalid(
            "Revoke a deploy token before creating another",
        )),
    }
}

#[cfg(test)]
#[path = "deploy_tokens_tests.rs"]
mod tests;
