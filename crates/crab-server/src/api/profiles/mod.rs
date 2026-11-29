use std::sync::Arc;

use axum::{
    Extension, Json, Router,
    extract::{Path, Query, State, rejection::JsonRejection},
    http::StatusCode,
    middleware,
    routing::get,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::catalog_browse::{self, Scope, Search};
use crate::{
    app::{self, Result},
    auth::{AccountAuthority, Principal},
    cells::{
        Address,
        directory::{
            self, ActorProfile, CreateProfile, CreateProfileInput, EditProfile, EditProfileInput,
            GetActor, ProfileOutcome,
            avatar::{AvatarConfig, GetOwnAvatar, SetAvatarInput, SetOwnAvatar},
        },
    },
    server::Server,
};

pub(in crate::api) mod attribution;
mod review_availability;
mod saved_replies;

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(super) struct OwnProfile {
    profile: Option<ActorProfile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    avatar: Option<AvatarConfig>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AvatarUpdate {
    avatar: Option<AvatarConfig>,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(super) struct AvatarResponse {
    avatar: Option<AvatarConfig>,
}

pub(super) fn routes(server: Arc<Server>) -> Router<Arc<Server>> {
    Router::new()
        .route("/api/profile", get(own).post(create).patch(edit))
        .route("/api/profile/avatar", get(get_avatar).put(put_avatar))
        .route("/api/actors/{id}", get(actor))
        .route("/api/actors/{id}/repositories", get(repositories))
        .route(
            "/api/profile/review-availability",
            get(review_availability::get).put(review_availability::put),
        )
        .layer(axum::extract::DefaultBodyLimit::max(2048))
        .route("/api/profile/saved-replies", get(saved_replies::list))
        .route(
            "/api/profile/saved-replies/{id}",
            axum::routing::put(saved_replies::put)
                .delete(saved_replies::delete)
                .layer(axum::extract::DefaultBodyLimit::max(12 * 1024)),
        )
        .route_layer(middleware::from_fn_with_state(server, app::admit))
}

async fn own(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
) -> Result<Json<OwnProfile>> {
    app::account(&principal)?;
    let account = crate::repository::access::credential_account(&server, &principal).await?;
    let cells = server.cells().ok_or(app::Error::CellUnavailable)?;
    let profile = match account {
        Some(account) => app::query_output(
            cells
                .query::<GetActor>(Address::Directory, None, account)
                .await,
        )?,
        None => None,
    };
    let avatar = match (&profile, account) {
        (Some(actor), _) => actor.avatar.clone(),
        (None, Some(account)) => app::query_output(
            cells
                .query::<GetOwnAvatar>(Address::Directory, None, account)
                .await,
        )?,
        (None, None) => None,
    };
    app::account(&principal)?;
    Ok(Json(OwnProfile { profile, avatar }))
}

async fn get_avatar(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
) -> Result<Json<AvatarResponse>> {
    let account = app::registered_account(&server, &principal).await?;
    let cells = server.cells().ok_or(app::Error::CellUnavailable)?;
    let avatar = app::query_output(
        cells
            .query::<GetOwnAvatar>(Address::Directory, None, account)
            .await,
    )?;
    app::account(&principal)?;
    Ok(Json(AvatarResponse { avatar }))
}

async fn put_avatar(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    input: std::result::Result<Json<AvatarUpdate>, JsonRejection>,
) -> Result<Json<AvatarResponse>> {
    let account = app::registered_account(&server, &principal).await?;
    let Json(input) = input.map_err(app::Error::Body)?;
    if let Some(ref avatar) = input.avatar {
        avatar.validate().map_err(app::Error::Invalid)?;
    }
    let cells = server.cells().ok_or(app::Error::CellUnavailable)?;
    let avatar = app::command_output(
        cells
            .command::<SetOwnAvatar>(
                Address::Directory,
                app::mutation_identity()?,
                SetAvatarInput {
                    account,
                    avatar: input.avatar,
                },
            )
            .await,
    )?;
    app::account(&principal)?;
    Ok(Json(AvatarResponse { avatar }))
}

async fn actor(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
) -> Result<Json<ActorProfile>> {
    app::account(&principal)?;
    let cells = server.cells().ok_or(app::Error::CellUnavailable)?;
    let profile = app::query_output(cells.query::<GetActor>(Address::Directory, None, id).await)?
        .ok_or(app::Error::NotFound)?;
    app::account(&principal)?;
    Ok(Json(profile))
}

async fn repositories(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
    Query(search): Query<Search>,
) -> Result<Json<serde_json::Value>> {
    app::account(&principal)?;
    let cells = server.cells().ok_or(app::Error::CellUnavailable)?;
    // Only profiles that already expose a public actor can be used here.
    app::query_output(cells.query::<GetActor>(Address::Directory, None, id).await)?
        .ok_or(app::Error::NotFound)?;
    let owner = if principal.is_local()
        && crate::repository::access::credential_account(&server, &principal).await? == Some(id)
    {
        AccountAuthority::Local
    } else {
        AccountAuthority::Account { account: id }
    };
    let page = catalog_browse::list(&server, &principal, Scope::Personal(owner), search).await?;
    app::account(&principal)?;
    Ok(page)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewProfile {
    request_id: Uuid,
    handle: String,
    name: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProfileEdit {
    version: u64,
    handle: String,
    name: String,
}

async fn create(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    input: std::result::Result<Json<NewProfile>, JsonRejection>,
) -> Result<(StatusCode, Json<ActorProfile>)> {
    let identity = app::account(&principal)?;
    let Json(input) = input.map_err(app::Error::Body)?;
    directory::validate_profile(&input.handle, &input.name).map_err(app::Error::Invalid)?;
    if input.request_id.is_nil() {
        return Err(app::Error::Invalid("Profile submission ID is invalid"));
    }
    let cells = server.cells().ok_or(app::Error::CellUnavailable)?;
    // Local mode has no verified callback to enroll its operator. Only this
    // explicit profile submission registers it; ordinary reads never allocate.
    let account = if principal.is_local() {
        let accounts = app::command_output(
            cells
                .command::<directory::RegisterAccounts>(
                    Address::Directory,
                    app::mutation_identity()?,
                    vec![identity],
                )
                .await,
        )?;
        match accounts.as_slice() {
            [account] if !account.is_nil() => *account,
            _ => {
                return Err(app::Error::CellContract(
                    "Local account registration returned an invalid result",
                ));
            }
        }
    } else {
        app::registered_account(&server, &principal).await?
    };
    namespace_available(&server, account, &input.handle).await?;
    let input = CreateProfileInput {
        submission_id: input.request_id,
        account,
        handle: input.handle,
        name: input.name,
    };
    let outcome = app::command_output(
        cells
            .command::<CreateProfile>(Address::Directory, app::mutation_identity()?, input)
            .await,
    )?;
    app::account(&principal)?;
    Ok((StatusCode::CREATED, Json(saved(outcome)?)))
}
async fn edit(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    input: std::result::Result<Json<ProfileEdit>, JsonRejection>,
) -> Result<Json<ActorProfile>> {
    app::account(&principal)?;
    let Json(input) = input.map_err(app::Error::Body)?;
    directory::validate_profile(&input.handle, &input.name).map_err(app::Error::Invalid)?;
    if !(1..=app::MAX_NUMBER).contains(&input.version) {
        return Err(app::Error::Invalid("Profile version is invalid"));
    }
    let cells = server.cells().ok_or(app::Error::CellUnavailable)?;
    let account = crate::repository::access::credential_account(&server, &principal)
        .await?
        .ok_or(app::Error::NotFound)?;
    let current = app::query_output(
        cells
            .query::<GetActor>(Address::Directory, None, account)
            .await,
    )?;
    if current.is_none_or(|profile| profile.handle != input.handle) {
        namespace_available(&server, account, &input.handle).await?;
    }
    let input = EditProfileInput {
        account,
        version: input.version,
        handle: input.handle,
        name: input.name,
    };
    let outcome = app::command_output(
        cells
            .command::<EditProfile>(Address::Directory, app::mutation_identity()?, input)
            .await,
    )?;
    app::account(&principal)?;
    Ok(Json(saved(outcome)?))
}
/// Rejects a username that cannot name this account's personal namespace.
///
/// Repositories keep their address when a username changes. Its namespace
/// stays with the former owner until those repositories move away.
async fn namespace_available(server: &Server, account: Uuid, handle: &str) -> Result<()> {
    if !crate::catalog::valid_account_namespace(handle) {
        return Err(app::Error::Invalid("This username is reserved"));
    }
    let Some(catalog) = server.catalog() else {
        return Ok(());
    };
    let (document, _) = catalog
        .load_snapshot()
        .await
        .map_err(|error| app::Error::Membership(Box::new(error)))?;
    if !document
        .repositories
        .iter()
        .any(|record| record.owner.eq_ignore_ascii_case(handle))
    {
        return Ok(());
    }
    let authority = AccountAuthority::Account { account };
    if document.namespace_bound_to(handle, &crate::catalog::NamespaceOwner::Personal(authority)) {
        Ok(())
    } else {
        Err(app::Error::ProfileHandleTaken)
    }
}

fn saved(outcome: ProfileOutcome) -> Result<ActorProfile> {
    match outcome {
        ProfileOutcome::Saved(profile) => Ok(profile),
        ProfileOutcome::HandleTaken => Err(app::Error::ProfileHandleTaken),
        ProfileOutcome::AlreadyRegistered => Err(app::Error::ProfileExists),
        ProfileOutcome::Conflict => Err(app::Error::Conflict),
        ProfileOutcome::RequestConflict => Err(app::Error::RequestConflict),
        ProfileOutcome::NotFound => Err(app::Error::NotFound),
    }
}

#[cfg(test)]
mod tests;
