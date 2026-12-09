use std::sync::Arc;

use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::StatusCode,
    middleware,
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

use crate::{
    app,
    auth::Principal,
    cells::{
        Address,
        package_registry::{
            RegistryRecord, RegistryVisibility, UpdateRegistryPolicyInput,
            manifests::{
                DeleteManifestOrTag, DeleteManifestOrTagInput, DeleteOutcome, ListImages,
                ListVersions, ListVersionsInput, ListVersionsOutput, RestoreManifest,
                RestoreManifestInput, RestoreOutcome, SetAliasOutcome, SetTagAlias,
                SetTagAliasInput,
            },
            tokens::{TokenScope, TokenSummary},
        },
        package_registry_catalog::ListOwnerRegistriesOutput,
    },
    packages::{
        CreatedRegistryToken, ECOSYSTEM_OCI, PackageError, cell_identity, cells, create_registry,
        create_registry_token, get_registry_by_id, list_owner_registries, list_registry_tokens,
        oci::auth::authorize_owner_management, retire_registry, revoke_registry_token,
        update_registry_policy, valid_image_name, valid_sha256_digest, valid_tag,
    },
    server::Server,
};

pub(super) fn routes(server: Arc<Server>) -> Router<Arc<Server>> {
    Router::new()
        .route(
            "/api/owners/{owner}/package-registries",
            get(list_registries).post(create_registry_handler),
        )
        .route(
            "/api/package-registries/{registry_id}",
            get(get_registry_handler)
                .patch(update_registry_handler)
                .delete(delete_registry_handler),
        )
        .route(
            "/api/package-registries/{registry_id}/images",
            get(list_images_handler),
        )
        .route(
            "/api/package-registries/{registry_id}/versions",
            get(list_versions_handler),
        )
        .route(
            "/api/package-registries/{registry_id}/aliases",
            put(set_alias_handler),
        )
        .route(
            "/api/package-registries/{registry_id}/versions/{digest}",
            delete(delete_version_handler),
        )
        .route(
            "/api/package-registries/{registry_id}/versions/{digest}/restore",
            post(restore_version_handler),
        )
        .route(
            "/api/package-registries/{registry_id}/tokens",
            get(list_tokens_handler).post(create_token_handler),
        )
        .route(
            "/api/package-registries/{registry_id}/tokens/{token_id}",
            delete(revoke_token_handler),
        )
        .layer(DefaultBodyLimit::max(64 * 1024))
        .route_layer(middleware::from_fn_with_state(server, app::admit))
}

#[derive(Debug)]
struct ApiPkgError(PackageError);

impl From<PackageError> for ApiPkgError {
    fn from(error: PackageError) -> Self {
        Self(error)
    }
}

impl From<crate::cells::Error> for ApiPkgError {
    fn from(error: crate::cells::Error) -> Self {
        Self(PackageError::Cell(error))
    }
}

impl IntoResponse for ApiPkgError {
    fn into_response(self) -> Response {
        let (status, code, message): (StatusCode, &str, String) = match &self.0 {
            PackageError::Invalid(msg) => {
                (StatusCode::BAD_REQUEST, "invalid_request", (*msg).into())
            }
            PackageError::NotFound => (
                StatusCode::NOT_FOUND,
                "not_found",
                "Package registry or resource not found".into(),
            ),
            PackageError::Conflict(msg) => (StatusCode::CONFLICT, "conflict", (*msg).into()),
            PackageError::Unavailable | PackageError::Cell(_) | PackageError::Storage(_) => (
                StatusCode::SERVICE_UNAVAILABLE,
                "unavailable",
                "Package registry service is temporarily unavailable".into(),
            ),
        };
        (
            status,
            Json(json!({ "error": { "code": code, "message": message } })),
        )
            .into_response()
    }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ListRegistriesQuery {
    after: Option<String>,
    limit: Option<usize>,
}

async fn list_registries(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(owner): Path<String>,
    Query(query): Query<ListRegistriesQuery>,
) -> Result<Json<ListOwnerRegistriesOutput>, ApiPkgError> {
    let _actor = authorize_owner_management(&server, &principal, &owner, false).await?;
    let page =
        list_owner_registries(&server, &owner, query.after, query.limit.unwrap_or(50)).await?;
    Ok(Json(page))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateRegistryRequest {
    #[serde(default)]
    request_id: Option<Uuid>,
    slug: String,
    #[serde(default = "default_ecosystem")]
    ecosystem: String,
    #[serde(default)]
    display_name: String,
    #[serde(default)]
    description: String,
    #[serde(default = "default_visibility")]
    visibility: RegistryVisibility,
}

fn default_ecosystem() -> String {
    ECOSYSTEM_OCI.to_owned()
}

fn default_visibility() -> RegistryVisibility {
    RegistryVisibility::Private
}

async fn create_registry_handler(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(owner): Path<String>,
    Json(input): Json<CreateRegistryRequest>,
) -> Result<(StatusCode, Json<RegistryRecord>), ApiPkgError> {
    let actor = authorize_owner_management(&server, &principal, &owner, true).await?;
    let request_id = input.request_id.unwrap_or_else(Uuid::now_v7);
    let record = create_registry(
        &server,
        &owner,
        &input.slug,
        &input.ecosystem,
        input.display_name,
        input.description,
        input.visibility,
        &actor,
        request_id,
    )
    .await?;
    Ok((StatusCode::CREATED, Json(record)))
}

async fn get_registry_handler(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(registry_id): Path<Uuid>,
) -> Result<Json<RegistryRecord>, ApiPkgError> {
    let record = get_registry_by_id(&server, registry_id)
        .await?
        .ok_or(PackageError::NotFound)?;
    let _actor = authorize_owner_management(&server, &principal, &record.owner, false).await?;
    Ok(Json(record))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateRegistryRequest {
    expected_policy_revision: u64,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    visibility: Option<RegistryVisibility>,
}

async fn update_registry_handler(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(registry_id): Path<Uuid>,
    Json(input): Json<UpdateRegistryRequest>,
) -> Result<Json<RegistryRecord>, ApiPkgError> {
    let record = get_registry_by_id(&server, registry_id)
        .await?
        .ok_or(PackageError::NotFound)?;
    let actor = authorize_owner_management(&server, &principal, &record.owner, true).await?;
    let updated = update_registry_policy(
        &server,
        registry_id,
        UpdateRegistryPolicyInput {
            expected_policy_revision: input.expected_policy_revision,
            display_name: input.display_name,
            description: input.description,
            visibility: input.visibility,
            actor,
        },
    )
    .await?;
    Ok(Json(updated))
}

async fn delete_registry_handler(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(registry_id): Path<Uuid>,
) -> Result<Json<RegistryRecord>, ApiPkgError> {
    let record = get_registry_by_id(&server, registry_id)
        .await?
        .ok_or(PackageError::NotFound)?;
    let actor = authorize_owner_management(&server, &principal, &record.owner, true).await?;
    let retired = retire_registry(&server, registry_id, &actor, Uuid::now_v7()).await?;
    Ok(Json(retired))
}

#[derive(Serialize)]
struct ImagesResponse {
    images: Vec<String>,
}

async fn list_images_handler(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(registry_id): Path<Uuid>,
) -> Result<Json<ImagesResponse>, ApiPkgError> {
    let record = get_registry_by_id(&server, registry_id)
        .await?
        .ok_or(PackageError::NotFound)?;
    let _actor = authorize_owner_management(&server, &principal, &record.owner, false).await?;
    let images = cells(&server)?
        .query::<ListImages>(Address::PackageRegistry(registry_id), None, ())
        .await?
        .output;
    Ok(Json(ImagesResponse { images }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListVersionsQuery {
    image: String,
    #[serde(default)]
    cursor: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

async fn list_versions_handler(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(registry_id): Path<Uuid>,
    Query(query): Query<ListVersionsQuery>,
) -> Result<Json<ListVersionsOutput>, ApiPkgError> {
    if !valid_image_name(&query.image) {
        return Err(PackageError::Invalid("invalid image name").into());
    }
    let record = get_registry_by_id(&server, registry_id)
        .await?
        .ok_or(PackageError::NotFound)?;
    let _actor = authorize_owner_management(&server, &principal, &record.owner, false).await?;
    let page = cells(&server)?
        .query::<ListVersions>(
            Address::PackageRegistry(registry_id),
            None,
            ListVersionsInput {
                image: query.image,
                after_digest: query.cursor,
                limit: query.limit.unwrap_or(25),
            },
        )
        .await?
        .output;
    Ok(Json(page))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetAliasRequest {
    image: String,
    tag: String,
    target_digest: String,
    expected_revision: u64,
}

async fn set_alias_handler(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(registry_id): Path<Uuid>,
    Json(input): Json<SetAliasRequest>,
) -> Result<Json<SetAliasOutcome>, ApiPkgError> {
    if !valid_image_name(&input.image)
        || !valid_tag(&input.tag)
        || !valid_sha256_digest(&input.target_digest)
    {
        return Err(PackageError::Invalid("invalid image, tag, or target digest").into());
    }
    let record = get_registry_by_id(&server, registry_id)
        .await?
        .ok_or(PackageError::NotFound)?;
    let actor = authorize_owner_management(&server, &principal, &record.owner, false).await?;
    let outcome = cells(&server)?
        .command::<SetTagAlias>(
            Address::PackageRegistry(registry_id),
            cell_identity()?,
            SetTagAliasInput {
                image: input.image,
                tag: input.tag,
                target_digest: input.target_digest,
                expected_revision: input.expected_revision,
                actor,
            },
        )
        .await?
        .output;
    match outcome {
        SetAliasOutcome::Updated { .. } => Ok(Json(outcome)),
        SetAliasOutcome::TargetNotFound => Err(PackageError::NotFound.into()),
        SetAliasOutcome::Conflict { .. } => {
            Err(PackageError::Conflict("tag alias revision changed").into())
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ImageQuery {
    image: String,
}

async fn delete_version_handler(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((registry_id, digest)): Path<(Uuid, String)>,
    Query(query): Query<ImageQuery>,
) -> Result<StatusCode, ApiPkgError> {
    if !valid_image_name(&query.image) || !valid_sha256_digest(&digest) {
        return Err(PackageError::Invalid("invalid image or digest").into());
    }
    let record = get_registry_by_id(&server, registry_id)
        .await?
        .ok_or(PackageError::NotFound)?;
    let actor = authorize_owner_management(&server, &principal, &record.owner, true).await?;
    let outcome = cells(&server)?
        .command::<DeleteManifestOrTag>(
            Address::PackageRegistry(registry_id),
            cell_identity()?,
            DeleteManifestOrTagInput {
                image: query.image,
                reference: digest,
                actor,
            },
        )
        .await?
        .output;
    match outcome {
        DeleteOutcome::Deleted => Ok(StatusCode::NO_CONTENT),
        DeleteOutcome::NotFound => Err(PackageError::NotFound.into()),
    }
}

async fn restore_version_handler(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((registry_id, digest)): Path<(Uuid, String)>,
    Query(query): Query<ImageQuery>,
) -> Result<Json<RestoreOutcome>, ApiPkgError> {
    if !valid_image_name(&query.image) || !valid_sha256_digest(&digest) {
        return Err(PackageError::Invalid("invalid image or digest").into());
    }
    let record = get_registry_by_id(&server, registry_id)
        .await?
        .ok_or(PackageError::NotFound)?;
    let actor = authorize_owner_management(&server, &principal, &record.owner, true).await?;
    let outcome = cells(&server)?
        .command::<RestoreManifest>(
            Address::PackageRegistry(registry_id),
            cell_identity()?,
            RestoreManifestInput {
                image: query.image,
                digest,
                actor,
            },
        )
        .await?
        .output;
    match outcome {
        RestoreOutcome::Restored(_) | RestoreOutcome::AlreadyActive(_) => Ok(Json(outcome)),
        RestoreOutcome::NotFound => Err(PackageError::NotFound.into()),
        RestoreOutcome::WindowExpired => {
            Err(PackageError::Conflict("restore window has expired").into())
        }
        RestoreOutcome::IncompleteGraph => {
            Err(PackageError::Conflict("referenced blobs are no longer retained").into())
        }
    }
}

#[derive(Serialize)]
struct TokensListResponse {
    tokens: Vec<TokenSummary>,
}

async fn list_tokens_handler(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(registry_id): Path<Uuid>,
) -> Result<Json<TokensListResponse>, ApiPkgError> {
    let record = get_registry_by_id(&server, registry_id)
        .await?
        .ok_or(PackageError::NotFound)?;
    let _actor = authorize_owner_management(&server, &principal, &record.owner, true).await?;
    let tokens = list_registry_tokens(&server, registry_id).await?;
    Ok(Json(TokensListResponse { tokens }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateTokenRequest {
    name: String,
    scope: TokenScope,
    #[serde(default)]
    expires_at_ms: Option<u64>,
}

async fn create_token_handler(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(registry_id): Path<Uuid>,
    Json(input): Json<CreateTokenRequest>,
) -> Result<(StatusCode, Json<CreatedRegistryToken>), ApiPkgError> {
    let record = get_registry_by_id(&server, registry_id)
        .await?
        .ok_or(PackageError::NotFound)?;
    let actor = authorize_owner_management(&server, &principal, &record.owner, true).await?;
    let created = create_registry_token(
        &server,
        registry_id,
        input.name,
        input.scope,
        input.expires_at_ms,
        &actor,
    )
    .await?;
    Ok((StatusCode::CREATED, Json(created)))
}

async fn revoke_token_handler(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((registry_id, token_id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, ApiPkgError> {
    let record = get_registry_by_id(&server, registry_id)
        .await?
        .ok_or(PackageError::NotFound)?;
    let actor = authorize_owner_management(&server, &principal, &record.owner, true).await?;
    revoke_registry_token(&server, registry_id, token_id, &actor).await?;
    Ok(StatusCode::NO_CONTENT)
}
