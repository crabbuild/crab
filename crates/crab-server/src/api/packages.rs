use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};

use axum::{
    Extension, Json, Router,
    body::Body,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    middleware,
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
};
use futures_util::{StreamExt, TryStreamExt, stream};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    app,
    auth::Principal,
    cells::{
        Address,
        package_registry::{
            ListSummariesInput, PublisherTeams, RegistryRecord, RegistryVisibility,
            UpdateRegistryPolicyInput,
            artifacts::{
                GetPackageDetail, GetPackageDetailInput, GetPackageUsage, ListPackageSummaries,
                ListVersionFiles, ListVersionFilesInput, ListVersionSummaries,
                ListVersionSummariesInput, PackageAssetRecord, PackageDetail, PackageSummaryPage,
                PackageTagView, PackageVersionActionInput, PackageVersionRecord,
                ResolvePackageAsset, ResolvePackageAssetInput, RestorePackageVersion,
                RestorePackageVersionOutcome, SetPackageTag, SetPackageTagInput,
                SetPackageTagOutcome, SetPackageYank, SetPackageYankInput, SetPackageYankOutcome,
                SoftDeletePackageVersion, VersionSummaryPage,
            },
            blobs::{BlobRecord, BlobStorageKind},
            deleted::{DeletedPage, ListDeleted},
            manifests::{
                ChildKind, ChildManifestMeta, DeleteManifestOrTag, DeleteManifestOrTagInput,
                DeleteOutcome, GetImageUsage, GetManifestInspectionMeta,
                GetManifestInspectionMetaInput, ImageSummaryPage, ListImageSummaries, ListVersions,
                ListVersionsInput, ListVersionsOutput, ManifestInspectionMeta, ManifestRecord,
                RestoreManifest, RestoreManifestInput, RestoreOutcome, SetAliasOutcome,
                SetTagAlias, SetTagAliasInput, TagAliasView, TagHistoryEntry,
            },
            retention::{RetentionApplied, RetentionPolicy, RetentionPreview},
            tokens::{ListTokens, ListTokensInput, TokenPage, TokenScope},
        },
        package_registry_catalog::RegistryRoute,
    },
    packages::{
        ECOSYSTEM_OCI, MAX_YANK_REASON_BYTES, PackageError, cell_identity, cells, create_registry,
        create_registry_token, get_registry_by_id, list_owner_registries,
        oci::auth::authorize_owner_management, package_storage, package_tags, protocols,
        registry_for_route, resolve_registry, retention, retire_registry, revoke_registry_token,
        update_registry_policy, valid_image_name, valid_sha256_digest, valid_tag,
        xet::XetRecipeSummary,
    },
    server::Server,
};

const MAX_INSPECT_CONFIG_BYTES: usize = 2 * 1024 * 1024;
const MAX_UI_ASSET_UPLOAD_BYTES: usize = 64 * 1024 * 1024;
/// Packages, or container images, one page of a registry's list shows.
const LIST_PAGE_ROWS: usize = 50;

pub(super) fn routes(server: Arc<Server>) -> Router<Arc<Server>> {
    let json_routes = Router::new()
        .route(
            "/api/owners/{owner}/package-registries",
            get(list_registries).post(create_registry_handler),
        )
        .route(
            "/api/owners/{owner}/package-registries/{slug}",
            get(get_owner_registry_handler),
        )
        .route(
            "/api/package-registries/{registry_id}",
            get(get_registry_handler)
                .patch(update_registry_handler)
                .delete(delete_registry_handler),
        )
        .route(
            "/api/package-registries/{registry_id}/publisher-teams",
            get(publisher_teams_handler),
        )
        .route(
            "/api/package-registries/{registry_id}/deleted",
            get(list_deleted_handler),
        )
        .route(
            "/api/package-registries/{registry_id}/usage",
            get(registry_usage_handler),
        )
        .route(
            "/api/package-registries/{registry_id}/images",
            get(list_images_handler),
        )
        .route(
            "/api/package-registries/{registry_id}/inspect",
            get(inspect_handler),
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
            "/api/package-registries/{registry_id}/packages",
            get(list_packages_handler),
        )
        .route(
            "/api/package-registries/{registry_id}/packages/detail",
            get(package_detail_handler),
        )
        .route(
            "/api/package-registries/{registry_id}/packages/tags",
            put(set_package_tag_handler),
        )
        .route(
            "/api/package-registries/{registry_id}/packages/yank",
            post(set_package_yank_handler),
        )
        .route(
            "/api/package-registries/{registry_id}/packages/versions",
            get(list_package_versions_handler).delete(delete_package_version_handler),
        )
        .route(
            "/api/package-registries/{registry_id}/packages/files",
            get(list_package_files_handler),
        )
        .route(
            "/api/package-registries/{registry_id}/packages/download",
            get(download_package_file),
        )
        .route(
            "/api/package-registries/{registry_id}/packages/versions/restore",
            post(restore_package_version_handler),
        )
        .route(
            "/api/package-registries/{registry_id}/tokens",
            get(list_tokens_handler).post(create_token_handler),
        )
        .route(
            "/api/package-registries/{registry_id}/tokens/{token_id}",
            delete(revoke_token_handler),
        )
        .route(
            "/api/package-registries/{registry_id}/retention",
            put(save_retention_handler),
        )
        .route(
            "/api/package-registries/{registry_id}/retention/preview",
            get(preview_retention_handler),
        )
        .route(
            "/api/package-registries/{registry_id}/retention/apply",
            post(apply_retention_handler),
        )
        .layer(DefaultBodyLimit::max(64 * 1024));

    let upload_routes = Router::new()
        .route(
            "/api/package-registries/{registry_id}/packages/upload",
            put(upload_package_asset_handler),
        )
        .layer(DefaultBodyLimit::max(MAX_UI_ASSET_UPLOAD_BYTES));

    let readers = Arc::new(tokio::sync::Semaphore::new(32));
    json_routes
        .merge(upload_routes)
        .route_layer(middleware::from_fn_with_state(
            (server, readers),
            app::admit_registry,
        ))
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
            PackageError::Cell(crate::cells::Error::AccessDenied) => (
                StatusCode::FORBIDDEN,
                "forbidden",
                "Registry write access denied".into(),
            ),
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
    routes_only: bool,
    include_usage: Option<bool>,
    ecosystem: Option<String>,
    prefix: String,
}

#[derive(Serialize)]
struct RegistrySampleItem {
    name: String,
    reference: Option<String>,
    size_bytes: u64,
    updated_at_ms: u64,
}

#[derive(Default, Serialize)]
struct RegistryUsageSummary {
    package_count: u64,
    version_count: u64,
    asset_count: u64,
    total_size_bytes: u64,
    latest_updated_at_ms: Option<u64>,
    sample_items: Vec<RegistrySampleItem>,
}

#[derive(Serialize)]
struct RegistriesResponse {
    items: Vec<RegistryRoute>,
    next_slug: Option<String>,
    registries: Vec<RegistryRecord>,
    stats: HashMap<Uuid, RegistryUsageSummary>,
}

async fn registry_usage_handler(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(registry_id): Path<Uuid>,
) -> Result<Json<RegistryUsageSummary>, ApiPkgError> {
    let registry = get_registry_by_id(&server, registry_id)
        .await?
        .ok_or(PackageError::NotFound)?;
    authorize_owner_management(&server, &principal, &registry.owner, false).await?;
    Ok(Json(summarize_registry_usage(&server, &registry).await?))
}

async fn summarize_registry_usage(
    server: &Server,
    record: &RegistryRecord,
) -> Result<RegistryUsageSummary, PackageError> {
    let registry_cells = cells(server)?;
    let addr = Address::PackageRegistry(record.id);
    if record.ecosystem == ECOSYSTEM_OCI {
        let usage = registry_cells
            .query::<GetImageUsage>(addr, None, ())
            .await?
            .output;
        return Ok(RegistryUsageSummary {
            package_count: usage.image_count,
            version_count: usage.manifest_count,
            asset_count: usage.tag_count,
            total_size_bytes: usage.total_size_bytes,
            latest_updated_at_ms: usage.recent.first().map(|item| item.updated_at_ms),
            sample_items: usage
                .recent
                .into_iter()
                .map(|item| RegistrySampleItem {
                    reference: item
                        .tags
                        .first()
                        .map(|tag| tag.tag.clone())
                        .or_else(|| item.latest_manifest.map(|manifest| manifest.digest)),
                    name: item.image,
                    size_bytes: item.total_size_bytes,
                    updated_at_ms: item.updated_at_ms,
                })
                .collect(),
        });
    }

    let usage = registry_cells
        .query::<GetPackageUsage>(addr, None, ())
        .await?
        .output;
    Ok(RegistryUsageSummary {
        package_count: usage.package_count,
        version_count: usage.version_count,
        asset_count: usage.asset_count,
        total_size_bytes: usage.total_size_bytes,
        latest_updated_at_ms: usage.recent.first().map(|item| item.updated_at_ms),
        sample_items: usage
            .recent
            .into_iter()
            .map(|item| RegistrySampleItem {
                name: item.package,
                reference: item.latest_version,
                size_bytes: item.total_size_bytes,
                updated_at_ms: item.updated_at_ms,
            })
            .collect(),
    })
}

async fn list_registries(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(owner): Path<String>,
    Query(query): Query<ListRegistriesQuery>,
) -> Result<Json<RegistriesResponse>, ApiPkgError> {
    let _actor = authorize_owner_management(&server, &principal, &owner, false).await?;
    let page = list_owner_registries(
        &server,
        &owner,
        query.after,
        query.limit.unwrap_or(50),
        query.ecosystem,
        query.prefix,
    )
    .await?;
    // A record and its usage each read the registry's own Cell. Views that
    // only name registries take them from the catalog alone.
    if query.routes_only {
        return Ok(Json(RegistriesResponse {
            items: page.items,
            next_slug: page.next_slug,
            registries: Vec::new(),
            stats: HashMap::new(),
        }));
    }
    // A cold Cell restores from storage first. After a restart, reading a
    // page of cold registries one at a time outlasts the request deadline.
    let read: Vec<_> = stream::iter(page.items.clone())
        .map(|route| {
            let server = &server;
            async move {
                let Some(record) = registry_for_route(server, &route).await? else {
                    return Ok(None);
                };
                let summary = if query.include_usage.unwrap_or(true) {
                    Some(summarize_registry_usage(server, &record).await?)
                } else {
                    None
                };
                Ok::<_, PackageError>(Some((record, summary)))
            }
        })
        .buffered(8)
        .try_filter_map(|read| async { Ok(read) })
        .try_collect()
        .await?;
    let mut registries = Vec::with_capacity(read.len());
    let mut stats = HashMap::with_capacity(read.len());
    for (record, summary) in read {
        if let Some(summary) = summary {
            stats.insert(record.id, summary);
        }
        registries.push(record);
    }
    Ok(Json(RegistriesResponse {
        items: page.items,
        next_slug: page.next_slug,
        registries,
        stats,
    }))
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

/// One registry by its slug, so a link to any registry opens without paging
/// through the owner's list.
async fn get_owner_registry_handler(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, slug)): Path<(String, String)>,
) -> Result<Json<RegistryRecord>, ApiPkgError> {
    let _actor = authorize_owner_management(&server, &principal, &owner, false).await?;
    let route = resolve_registry(&server, &owner, &slug)
        .await?
        .ok_or(PackageError::NotFound)?;
    let record = registry_for_route(&server, &route)
        .await?
        .ok_or(PackageError::NotFound)?;
    Ok(Json(record))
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
    writes_paused: Option<bool>,
    quota_bytes: Option<u64>,
    short_lived_writers: Option<bool>,
    publisher_teams: Option<Vec<Uuid>>,
}

async fn publisher_teams_handler(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(registry_id): Path<Uuid>,
) -> Result<Json<Vec<Uuid>>, ApiPkgError> {
    let record = get_registry_by_id(&server, registry_id)
        .await?
        .ok_or(PackageError::NotFound)?;
    authorize_owner_management(&server, &principal, &record.owner, true).await?;
    let teams = cells(&server)?
        .query::<PublisherTeams>(Address::PackageRegistry(registry_id), None, ())
        .await?
        .output;
    Ok(Json(teams))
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
    if let Some(teams) = &input.publisher_teams
        && !teams.is_empty()
    {
        crate::packages::oci::auth::validate_publisher_teams(&server, &record.owner, teams).await?;
    }
    let updated = update_registry_policy(
        &server,
        registry_id,
        UpdateRegistryPolicyInput {
            expected_policy_revision: input.expected_policy_revision,
            display_name: input.display_name,
            description: input.description,
            visibility: input.visibility,
            writes_paused: input.writes_paused,
            quota_bytes: input.quota_bytes,
            publisher_teams: input.publisher_teams,
            short_lived_writers: input.short_lived_writers,
            actor,
        },
    )
    .await?;
    Ok(Json(updated))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SaveRetentionRequest {
    expected_policy_revision: u64,
    /// The rules to keep, or `null` to keep every version.
    retention: Option<RetentionPolicy>,
}

async fn save_retention_handler(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(registry_id): Path<Uuid>,
    Json(input): Json<SaveRetentionRequest>,
) -> Result<Json<RegistryRecord>, ApiPkgError> {
    let record = get_registry_by_id(&server, registry_id)
        .await?
        .ok_or(PackageError::NotFound)?;
    let actor = authorize_owner_management(&server, &principal, &record.owner, true).await?;
    let updated = retention::save(
        &server,
        &record,
        input.expected_policy_revision,
        input.retention,
        actor,
    )
    .await?;
    Ok(Json(updated))
}

/// Rules to preview; without both fields the preview uses the saved rules.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RetentionPreviewQuery {
    delete_after_days: Option<u32>,
    keep_latest: Option<u32>,
}

async fn preview_retention_handler(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(registry_id): Path<Uuid>,
    Query(query): Query<RetentionPreviewQuery>,
) -> Result<Json<RetentionPreview>, ApiPkgError> {
    let record = get_registry_by_id(&server, registry_id)
        .await?
        .ok_or(PackageError::NotFound)?;
    authorize_owner_management(&server, &principal, &record.owner, true).await?;
    let policy = match (query.delete_after_days, query.keep_latest) {
        (Some(delete_after_days), Some(keep_latest)) => Some(RetentionPolicy {
            delete_after_days,
            keep_latest,
        }),
        (None, None) => None,
        _ => {
            return Err(PackageError::Invalid(
                "a preview needs both delete_after_days and keep_latest",
            )
            .into());
        }
    };
    let preview = retention::preview(&server, &record, policy, 50).await?;
    Ok(Json(preview))
}

async fn apply_retention_handler(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(registry_id): Path<Uuid>,
) -> Result<Json<RetentionApplied>, ApiPkgError> {
    let record = get_registry_by_id(&server, registry_id)
        .await?
        .ok_or(PackageError::NotFound)?;
    let actor = authorize_owner_management(&server, &principal, &record.owner, true).await?;
    let applied = retention::apply(&server, record.id, &actor).await?;
    Ok(Json(applied))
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

async fn list_images_handler(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(registry_id): Path<Uuid>,
    Query(query): Query<ListQuery>,
) -> Result<Json<ImageSummaryPage>, ApiPkgError> {
    let record = get_registry_by_id(&server, registry_id)
        .await?
        .ok_or(PackageError::NotFound)?;
    let _actor = authorize_owner_management(&server, &principal, &record.owner, false).await?;
    let page = cells(&server)?
        .query::<ListImageSummaries>(
            Address::PackageRegistry(registry_id),
            None,
            query.summaries()?,
        )
        .await?
        .output;
    Ok(Json(page))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InspectQuery {
    image: String,
    reference: String,
    #[serde(default)]
    include_deleted: bool,
}

#[derive(Serialize)]
struct InspectPlatformEntry {
    digest: String,
    media_type: String,
    size: u64,
    os: Option<String>,
    architecture: Option<String>,
    variant: Option<String>,
    annotations: BTreeMap<String, String>,
    present: bool,
}

#[derive(Serialize)]
struct InspectHistoryEntry {
    index: usize,
    created: Option<String>,
    created_by: Option<String>,
    comment: Option<String>,
    empty_layer: bool,
    matched_layer_digest: Option<String>,
}

#[derive(Serialize)]
struct InspectImageConfig {
    digest: String,
    size: u64,
    media_type: Option<String>,
    architecture: Option<String>,
    os: Option<String>,
    variant: Option<String>,
    author: Option<String>,
    created: Option<String>,
    env: Vec<String>,
    entrypoint: Vec<String>,
    cmd: Vec<String>,
    working_dir: Option<String>,
    user: Option<String>,
    exposed_ports: Vec<String>,
    volumes: Vec<String>,
    labels: BTreeMap<String, String>,
    history: Vec<InspectHistoryEntry>,
    rootfs_diff_ids: Vec<String>,
}

#[derive(Serialize)]
struct InspectLayerView {
    index: usize,
    digest: String,
    diff_id: Option<String>,
    media_type: String,
    size: u64,
    annotations: BTreeMap<String, String>,
    storage_kind: BlobStorageKind,
    xet_recipe: Option<XetRecipeSummary>,
    created_by: Option<String>,
    comment: Option<String>,
    created: Option<String>,
}

#[derive(Serialize)]
struct InspectResponse {
    registry: RegistryRecord,
    manifest: ManifestRecord,
    resolved_tag: Option<String>,
    tags: Vec<TagAliasView>,
    raw_manifest: Value,
    is_index: bool,
    platforms: Vec<InspectPlatformEntry>,
    target_manifest: ManifestRecord,
    raw_target_manifest: Value,
    config: Option<InspectImageConfig>,
    layers: Vec<InspectLayerView>,
    referrers: Vec<ManifestRecord>,
    tag_history: Vec<TagHistoryEntry>,
}

async fn inspect_handler(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(registry_id): Path<Uuid>,
    Query(query): Query<InspectQuery>,
) -> Result<Json<InspectResponse>, ApiPkgError> {
    if !valid_image_name(&query.image) {
        return Err(PackageError::Invalid("invalid image repository name").into());
    }
    if query.reference.starts_with("sha256:") {
        if !valid_sha256_digest(&query.reference) {
            return Err(PackageError::Invalid("invalid sha256 digest").into());
        }
    } else if !valid_tag(&query.reference) {
        return Err(PackageError::Invalid("invalid tag reference").into());
    }

    let registry = get_registry_by_id(&server, registry_id)
        .await?
        .ok_or(PackageError::NotFound)?;
    let _actor = authorize_owner_management(&server, &principal, &registry.owner, false).await?;

    let meta = cells(&server)?
        .query::<GetManifestInspectionMeta>(
            Address::PackageRegistry(registry_id),
            None,
            GetManifestInspectionMetaInput {
                image: query.image,
                reference: query.reference,
                include_deleted: query.include_deleted,
            },
        )
        .await?
        .output
        .ok_or(PackageError::NotFound)?;

    let response = build_inspect_response(&server, registry, meta).await?;
    Ok(Json(response))
}

async fn build_inspect_response(
    server: &Server,
    registry: RegistryRecord,
    meta: ManifestInspectionMeta,
) -> Result<InspectResponse, ApiPkgError> {
    let storage = package_storage(server)?;
    let raw_manifest_bytes = storage
        .read_manifest(
            registry.id,
            meta.manifest.storage_generation,
            meta.manifest.locator_id,
        )
        .await
        .map_err(|_| PackageError::Unavailable)?;
    let raw_manifest: Value = serde_json::from_slice(&raw_manifest_bytes).unwrap_or(Value::Null);

    let is_index = !meta.child_manifests.is_empty() || raw_manifest.get("manifests").is_some();
    let child_by_digest: HashMap<&str, &ChildManifestMeta> = meta
        .child_manifests
        .iter()
        .map(|child| (child.digest.as_str(), child))
        .collect();
    let platforms = extract_platforms(&raw_manifest, &meta.child_manifests, &child_by_digest);

    let selected_child = select_default_child(&meta.child_manifests);
    let (target_manifest, target_edges, raw_target_manifest) = match selected_child {
        Some(child) => {
            if let Some(child_record) = &child.manifest {
                let raw_child_bytes = storage
                    .read_manifest(
                        registry.id,
                        child_record.storage_generation,
                        child_record.locator_id,
                    )
                    .await
                    .ok();
                let raw_child = raw_child_bytes
                    .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                    .unwrap_or(Value::Null);
                (child_record.clone(), child.edges.as_slice(), raw_child)
            } else {
                (
                    meta.manifest.clone(),
                    meta.edges.as_slice(),
                    raw_manifest.clone(),
                )
            }
        }
        None => (
            meta.manifest.clone(),
            meta.edges.as_slice(),
            raw_manifest.clone(),
        ),
    };

    let blob_by_digest: HashMap<&str, &BlobRecord> = meta
        .blobs
        .iter()
        .map(|blob| (blob.digest.as_str(), blob))
        .collect();

    let mut config = None;
    if let Some(config_digest) = target_manifest.config_digest.as_deref().or_else(|| {
        raw_target_manifest
            .get("config")
            .and_then(|c| c.get("digest"))
            .and_then(Value::as_str)
    }) {
        let config_media_type = raw_target_manifest
            .get("config")
            .and_then(|c| c.get("mediaType"))
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        if let Some(blob) = blob_by_digest.get(config_digest)
            && let Ok(Some(raw_cfg_bytes)) = storage
                .read_blob_bounded(
                    registry.id,
                    blob.storage_generation,
                    blob.locator_id,
                    blob.storage_kind,
                    MAX_INSPECT_CONFIG_BYTES,
                )
                .await
            && let Ok(cfg_json) = serde_json::from_slice::<Value>(&raw_cfg_bytes)
        {
            config = Some(parse_oci_image_config(
                config_digest.to_owned(),
                blob.size,
                config_media_type,
                &cfg_json,
            ));
        }
    }

    let mut layers = extract_layers(&raw_target_manifest, target_edges, &blob_by_digest);
    for layer in &mut layers {
        if layer.storage_kind == BlobStorageKind::Xet
            && let Some(blob) = blob_by_digest.get(layer.digest.as_str())
        {
            layer.xet_recipe = storage
                .read_xet_recipe_summary(registry.id, blob.storage_generation, blob.locator_id)
                .await
                .ok();
        }
    }

    if let Some(cfg) = &mut config {
        for (idx, diff_id) in cfg.rootfs_diff_ids.iter().enumerate() {
            if let Some(layer) = layers.get_mut(idx) {
                layer.diff_id = Some(diff_id.clone());
            }
        }
        let mut layer_cursor = 0_usize;
        for entry in &mut cfg.history {
            if entry.empty_layer {
                continue;
            }
            if let Some(layer) = layers.get_mut(layer_cursor) {
                entry.matched_layer_digest = Some(layer.digest.clone());
                layer.created_by = entry.created_by.clone();
                layer.comment = entry.comment.clone();
                layer.created = entry.created.clone();
                layer_cursor += 1;
            }
        }
    }

    Ok(InspectResponse {
        registry,
        manifest: meta.manifest,
        resolved_tag: meta.resolved_tag,
        tags: meta.tags,
        raw_manifest,
        is_index,
        platforms,
        target_manifest,
        raw_target_manifest,
        config,
        layers,
        referrers: meta.referrers,
        tag_history: meta.tag_history,
    })
}

fn select_default_child(children: &[ChildManifestMeta]) -> Option<&ChildManifestMeta> {
    let available: Vec<&ChildManifestMeta> = children
        .iter()
        .filter(|child| child.manifest.is_some())
        .collect();
    if available.is_empty() {
        return None;
    }
    let find_os_arch = |target_os: &str, target_arch: &str| {
        available.iter().copied().find(|child| {
            let Some(raw) = child.platform_json.as_deref() else {
                return false;
            };
            let Ok(v) = serde_json::from_str::<Value>(raw) else {
                return false;
            };
            v.get("os").and_then(Value::as_str) == Some(target_os)
                && v.get("architecture").and_then(Value::as_str) == Some(target_arch)
        })
    };
    find_os_arch("linux", "amd64")
        .or_else(|| find_os_arch("linux", "arm64"))
        .or_else(|| available.first().copied())
}

fn extract_platforms(
    raw_manifest: &Value,
    child_manifests: &[ChildManifestMeta],
    child_by_digest: &HashMap<&str, &ChildManifestMeta>,
) -> Vec<InspectPlatformEntry> {
    if let Some(entries) = raw_manifest.get("manifests").and_then(Value::as_array) {
        return entries
            .iter()
            .filter_map(|entry| {
                let digest = entry.get("digest").and_then(Value::as_str)?.to_owned();
                let media_type = entry
                    .get("mediaType")
                    .and_then(Value::as_str)
                    .unwrap_or("application/vnd.oci.image.manifest.v1+json")
                    .to_owned();
                let size = entry.get("size").and_then(Value::as_u64).unwrap_or(0);
                let platform = entry.get("platform");
                let present = child_by_digest
                    .get(digest.as_str())
                    .is_some_and(|child| child.manifest.is_some());
                Some(InspectPlatformEntry {
                    digest,
                    media_type,
                    size,
                    os: str_field(platform, "os"),
                    architecture: str_field(platform, "architecture"),
                    variant: str_field(platform, "variant"),
                    annotations: string_map_field(entry.get("annotations")),
                    present,
                })
            })
            .collect();
    }
    child_manifests
        .iter()
        .map(|child| {
            let platform = child
                .platform_json
                .as_deref()
                .and_then(|raw| serde_json::from_str::<Value>(raw).ok());
            InspectPlatformEntry {
                digest: child.digest.clone(),
                media_type: child.media_type.clone(),
                size: child.size,
                os: str_field(platform.as_ref(), "os"),
                architecture: str_field(platform.as_ref(), "architecture"),
                variant: str_field(platform.as_ref(), "variant"),
                annotations: BTreeMap::new(),
                present: child.manifest.is_some(),
            }
        })
        .collect()
}

fn extract_layers(
    raw_manifest: &Value,
    edges: &[crate::cells::package_registry::manifests::ManifestEdgeInput],
    blob_by_digest: &HashMap<&str, &BlobRecord>,
) -> Vec<InspectLayerView> {
    if let Some(raw_layers) = raw_manifest.get("layers").and_then(Value::as_array) {
        return raw_layers
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| {
                let digest = entry.get("digest").and_then(Value::as_str)?.to_owned();
                let media_type = entry
                    .get("mediaType")
                    .and_then(Value::as_str)
                    .unwrap_or("application/octet-stream")
                    .to_owned();
                let size = entry.get("size").and_then(Value::as_u64).unwrap_or(0);
                let storage_kind = blob_by_digest
                    .get(digest.as_str())
                    .map_or(BlobStorageKind::Whole, |blob| blob.storage_kind);
                Some(InspectLayerView {
                    index,
                    digest,
                    diff_id: None,
                    media_type,
                    size,
                    annotations: string_map_field(entry.get("annotations")),
                    storage_kind,
                    xet_recipe: None,
                    created_by: None,
                    comment: None,
                    created: None,
                })
            })
            .collect();
    }
    edges
        .iter()
        .filter(|edge| edge.child_kind == ChildKind::Layer)
        .enumerate()
        .map(|(index, edge)| {
            let storage_kind = blob_by_digest
                .get(edge.child_digest.as_str())
                .map_or(BlobStorageKind::Whole, |blob| blob.storage_kind);
            InspectLayerView {
                index,
                digest: edge.child_digest.clone(),
                diff_id: None,
                media_type: edge.media_type.clone(),
                size: edge.size,
                annotations: BTreeMap::new(),
                storage_kind,
                xet_recipe: None,
                created_by: None,
                comment: None,
                created: None,
            }
        })
        .collect()
}

fn parse_oci_image_config(
    digest: String,
    size: u64,
    media_type: Option<String>,
    root: &Value,
) -> InspectImageConfig {
    let cfg = root.get("config");
    let history = root
        .get("history")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .enumerate()
                .map(|(index, item)| InspectHistoryEntry {
                    index,
                    created: str_field(Some(item), "created"),
                    created_by: str_field(Some(item), "created_by"),
                    comment: str_field(Some(item), "comment"),
                    empty_layer: item
                        .get("empty_layer")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    matched_layer_digest: None,
                })
                .collect()
        })
        .unwrap_or_default();
    let rootfs_diff_ids = string_vec_field(root.get("rootfs").and_then(|r| r.get("diff_ids")));
    InspectImageConfig {
        digest,
        size,
        media_type,
        architecture: str_field(Some(root), "architecture"),
        os: str_field(Some(root), "os"),
        variant: str_field(Some(root), "variant"),
        author: str_field(Some(root), "author"),
        created: str_field(Some(root), "created"),
        env: string_vec_field(cfg.and_then(|c| c.get("Env"))),
        entrypoint: string_vec_field(cfg.and_then(|c| c.get("Entrypoint"))),
        cmd: string_vec_field(cfg.and_then(|c| c.get("Cmd"))),
        working_dir: str_field(cfg, "WorkingDir").filter(|value| !value.is_empty()),
        user: str_field(cfg, "User").filter(|value| !value.is_empty()),
        exposed_ports: sorted_object_keys(cfg.and_then(|c| c.get("ExposedPorts"))),
        volumes: sorted_object_keys(cfg.and_then(|c| c.get("Volumes"))),
        labels: string_map_field(cfg.and_then(|c| c.get("Labels"))),
        history,
        rootfs_diff_ids,
    }
}

fn str_field(value: Option<&Value>, key: &str) -> Option<String> {
    value
        .and_then(|obj| obj.get(key))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
}

fn string_vec_field(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn sorted_object_keys(value: Option<&Value>) -> Vec<String> {
    let mut keys: Vec<String> = value
        .and_then(Value::as_object)
        .map(|obj| obj.keys().cloned().collect())
        .unwrap_or_default();
    keys.sort();
    keys
}

fn string_map_field(value: Option<&Value>) -> BTreeMap<String, String> {
    value
        .and_then(Value::as_object)
        .map(|obj| {
            obj.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
                .collect()
        })
        .unwrap_or_default()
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
    let actor = authorize_owner_management(&server, &principal, &record.owner, true).await?;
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

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct DeletedQuery {
    before_ms: Option<i64>,
    before_package: Option<String>,
    before_version: Option<String>,
}

async fn list_deleted_handler(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(registry_id): Path<Uuid>,
    Query(query): Query<DeletedQuery>,
) -> Result<Json<DeletedPage>, ApiPkgError> {
    let registry = get_registry_by_id(&server, registry_id)
        .await?
        .ok_or(PackageError::NotFound)?;
    authorize_owner_management(&server, &principal, &registry.owner, true).await?;
    let before = match (query.before_ms, query.before_package, query.before_version) {
        (None, None, None) => None,
        (Some(at), Some(name), Some(reference))
            if at >= 0 && !name.is_empty() && !reference.is_empty() =>
        {
            Some((at, name, reference))
        }
        _ => return Err(PackageError::Invalid("invalid deleted version cursor").into()),
    };
    let page = cells(&server)?
        .query::<ListDeleted>(Address::PackageRegistry(registry_id), None, before)
        .await?
        .output;
    Ok(Json(page))
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct TokensQuery {
    before_ms: Option<u64>,
    before_id: Option<Uuid>,
    limit: Option<usize>,
}

async fn list_tokens_handler(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(registry_id): Path<Uuid>,
    Query(query): Query<TokensQuery>,
) -> Result<Json<TokenPage>, ApiPkgError> {
    let record = get_registry_by_id(&server, registry_id)
        .await?
        .ok_or(PackageError::NotFound)?;
    authorize_owner_management(&server, &principal, &record.owner, true).await?;
    let before = match (query.before_ms, query.before_id) {
        (Some(at), Some(id)) if i64::try_from(at).is_ok() && !id.is_nil() => Some((at, id)),
        (None, None) => None,
        _ => return Err(PackageError::Invalid("provide both before_ms and before_id").into()),
    };
    let page = cells(&server)?
        .query::<ListTokens>(
            Address::PackageRegistry(registry_id),
            None,
            ListTokensInput {
                before,
                limit: query.limit.unwrap_or(200),
            },
        )
        .await?
        .output;
    Ok(Json(page))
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
) -> Result<Response, ApiPkgError> {
    let record = get_registry_by_id(&server, registry_id)
        .await?
        .ok_or(PackageError::NotFound)?;
    let actor = authorize_owner_management(&server, &principal, &record.owner, true).await?;
    if input.name.trim().is_empty() || input.name.len() > 128 {
        return Err(PackageError::Invalid("token name must be 1 to 128 bytes").into());
    }
    let created = create_registry_token(
        &server,
        registry_id,
        input.name,
        input.scope,
        input.expires_at_ms,
        &actor,
    )
    .await?;
    Ok((
        StatusCode::CREATED,
        [(header::CACHE_CONTROL, "no-store")],
        Json(created),
    )
        .into_response())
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

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ListQuery {
    /// Only packages or images whose name contains this text, ignoring case.
    q: String,
    /// How many matches come before the page.
    skip: u64,
    after: Option<String>,
}

impl ListQuery {
    fn summaries(self) -> Result<ListSummariesInput, PackageError> {
        if self.skip != 0 && self.after.is_some() {
            return Err(PackageError::Invalid("use either skip or after"));
        }
        Ok(ListSummariesInput {
            name_contains: self.q,
            skip: self.skip,
            after: self.after,
            limit: LIST_PAGE_ROWS,
        })
    }
}

async fn list_packages_handler(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(registry_id): Path<Uuid>,
    Query(query): Query<ListQuery>,
) -> Result<Json<PackageSummaryPage>, ApiPkgError> {
    let record = get_registry_by_id(&server, registry_id)
        .await?
        .ok_or(PackageError::NotFound)?;
    let _actor = authorize_owner_management(&server, &principal, &record.owner, false).await?;
    let page = cells(&server)?
        .query::<ListPackageSummaries>(
            Address::PackageRegistry(registry_id),
            None,
            query.summaries()?,
        )
        .await?
        .output;
    Ok(Json(page))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PackageDetailQuery {
    package: String,
    #[serde(default)]
    version: Option<String>,
}

#[derive(Serialize)]
struct PackageAssetView {
    #[serde(flatten)]
    record: PackageAssetRecord,
    storage_kind: BlobStorageKind,
    xet_recipe: Option<XetRecipeSummary>,
    download_path: String,
    browser_download_path: String,
}

#[derive(Serialize)]
struct PackageFilesResponse {
    files: Vec<PackageAssetView>,
    more: bool,
}

/// The package page: one version with the first page of its files, and
/// counts over every version. The version list pages on its own route, so
/// choosing a version keeps the list's place.
#[derive(Serialize)]
struct PackageDetailResponse {
    registry: RegistryRecord,
    package: String,
    display_name: String,
    #[serde(flatten)]
    detail: PackageDetail,
    files: PackageFilesResponse,
    tags: Vec<PackageTagView>,
}

async fn package_detail_handler(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(registry_id): Path<Uuid>,
    Query(query): Query<PackageDetailQuery>,
) -> Result<Json<PackageDetailResponse>, ApiPkgError> {
    if query.package.trim().is_empty() {
        return Err(PackageError::Invalid("package name is required").into());
    }
    let registry = get_registry_by_id(&server, registry_id)
        .await?
        .ok_or(PackageError::NotFound)?;
    let _actor = authorize_owner_management(&server, &principal, &registry.owner, false).await?;
    let address = Address::PackageRegistry(registry_id);
    let detail = cells(&server)?
        .query::<GetPackageDetail>(
            address,
            None,
            GetPackageDetailInput {
                package: query.package.clone(),
                version: query.version,
            },
        )
        .await?
        .output
        .ok_or(PackageError::NotFound)?;
    let files = package_files(
        &server,
        &registry,
        &query.package,
        &detail.version.version,
        None,
    )
    .await?;
    let tags = package_tags(&server, registry.id, &query.package).await?;
    Ok(Json(PackageDetailResponse {
        registry,
        package: query.package,
        display_name: detail.version.display_name.clone(),
        detail,
        files,
        tags,
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PackageVersionsQuery {
    package: String,
    /// The publication time and version of the previous page's last version.
    #[serde(default)]
    before_ms: Option<u64>,
    #[serde(default)]
    before_version: Option<String>,
}

async fn list_package_versions_handler(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(registry_id): Path<Uuid>,
    Query(query): Query<PackageVersionsQuery>,
) -> Result<Json<VersionSummaryPage>, ApiPkgError> {
    let registry = get_registry_by_id(&server, registry_id)
        .await?
        .ok_or(PackageError::NotFound)?;
    let _actor = authorize_owner_management(&server, &principal, &registry.owner, false).await?;
    let before = match (query.before_ms, query.before_version) {
        (Some(before_ms), Some(version)) => Some((before_ms, version)),
        (None, None) => None,
        _ => {
            return Err(PackageError::Invalid(
                "a version cursor needs both before_ms and before_version",
            )
            .into());
        }
    };
    let page = cells(&server)?
        .query::<ListVersionSummaries>(
            Address::PackageRegistry(registry_id),
            None,
            ListVersionSummariesInput {
                package: query.package,
                before,
            },
        )
        .await?
        .output;
    Ok(Json(page))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PackageFilesQuery {
    package: String,
    version: String,
    /// The previous page's last file name.
    #[serde(default)]
    after: Option<String>,
}

async fn list_package_files_handler(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(registry_id): Path<Uuid>,
    Query(query): Query<PackageFilesQuery>,
) -> Result<Json<PackageFilesResponse>, ApiPkgError> {
    let registry = get_registry_by_id(&server, registry_id)
        .await?
        .ok_or(PackageError::NotFound)?;
    let _actor = authorize_owner_management(&server, &principal, &registry.owner, false).await?;
    let files = package_files(
        &server,
        &registry,
        &query.package,
        &query.version,
        query.after,
    )
    .await?;
    Ok(Json(files))
}

/// A page of one version's files. Each Xet file costs a storage read for its
/// recipe summary, which the page's row limit bounds.
async fn package_files(
    server: &Server,
    registry: &RegistryRecord,
    package: &str,
    version: &str,
    after: Option<String>,
) -> Result<PackageFilesResponse, ApiPkgError> {
    let page = cells(server)?
        .query::<ListVersionFiles>(
            Address::PackageRegistry(registry.id),
            None,
            ListVersionFilesInput {
                package: package.to_owned(),
                version: version.to_owned(),
                after,
            },
        )
        .await?
        .output;
    let storage = package_storage(server)?;
    let mut files = Vec::with_capacity(page.files.len());
    for file in page.files {
        let xet_recipe = match &file.blob {
            Some(blob) if blob.storage_kind == BlobStorageKind::Xet => storage
                .read_xet_recipe_summary(registry.id, blob.storage_generation, blob.locator_id)
                .await
                .ok(),
            _ => None,
        };
        files.push(PackageAssetView {
            storage_kind: file
                .blob
                .map_or(BlobStorageKind::Whole, |blob| blob.storage_kind),
            xet_recipe,
            browser_download_path: format!(
                "/api/package-registries/{}/packages/download?package={}&version={}&filename={}",
                registry.id,
                urlencoding::encode(package),
                urlencoding::encode(version),
                urlencoding::encode(&file.record.filename),
            ),
            download_path: build_asset_download_path(
                registry,
                package,
                version,
                &file.record.filename,
            ),
            record: file.record,
        });
    }
    Ok(PackageFilesResponse {
        files,
        more: page.more,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DownloadQuery {
    package: String,
    version: String,
    filename: String,
}

// Package managers authenticate separately. A browser session may download
// only a live file in the registry the member just opened.
async fn download_package_file(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(registry_id): Path<Uuid>,
    Query(query): Query<DownloadQuery>,
    method: Method,
    headers: HeaderMap,
) -> Result<Response, ApiPkgError> {
    let registry = get_registry_by_id(&server, registry_id)
        .await?
        .ok_or(PackageError::NotFound)?;
    authorize_owner_management(&server, &principal, &registry.owner, false).await?;
    let file = cells(&server)?
        .query::<ResolvePackageAsset>(
            Address::PackageRegistry(registry_id),
            None,
            ResolvePackageAssetInput {
                package: Some(query.package),
                version: Some(query.version),
                filename: Some(query.filename),
            },
        )
        .await?
        .output
        .ok_or(PackageError::NotFound)?;
    let disposition = HeaderValue::from_str(&format!(
        "attachment; filename*=UTF-8''{}",
        urlencoding::encode(&file.asset.filename)
    ))
    .map_err(|_| PackageError::Invalid("invalid download filename"))?;
    let mut response = match protocols::stream_blob_response(
        &server,
        &registry,
        &file.blob,
        "application/octet-stream",
        &headers,
        method == Method::HEAD,
    )
    .await
    {
        Ok(response) => response,
        Err(error) => return Ok(error.into_response()),
    };
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_DISPOSITION, disposition);
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    Ok(response)
}

fn build_asset_download_path(
    registry: &RegistryRecord,
    package: &str,
    version: &str,
    filename: &str,
) -> String {
    let base = format!(
        "/pkg/{}/{}/{}",
        registry.owner, registry.slug, registry.ecosystem
    );
    match registry.ecosystem.as_str() {
        "npm" => {
            let encoded = package.replace('/', "%2F");
            format!("{base}/{encoded}/-/{filename}")
        }
        "pypi" => format!("{base}/files/{package}/{version}/{filename}"),
        "cargo" => format!("{base}/api/v1/crates/{package}/{version}/download"),
        "nuget" => format!("{base}/v3-flatcontainer/{package}/{version}/{filename}"),
        "rubygems" => format!("{base}/gems/{filename}"),
        "maven" => {
            if let Some((group, artifact)) = package.split_once(':') {
                let group_path = group.replace('.', "/");
                format!("{base}/{group_path}/{artifact}/{version}/{filename}")
            } else {
                format!("{base}/{package}/{version}/{filename}")
            }
        }
        _ => format!("{base}/{package}/{version}/{filename}"),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetPackageTagRequest {
    package: String,
    tag: String,
    target_version: String,
    #[serde(default)]
    expected_revision: Option<u64>,
}

async fn set_package_tag_handler(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(registry_id): Path<Uuid>,
    Json(input): Json<SetPackageTagRequest>,
) -> Result<Json<SetPackageTagOutcome>, ApiPkgError> {
    if input.package.trim().is_empty()
        || input.tag.trim().is_empty()
        || input.target_version.trim().is_empty()
    {
        return Err(PackageError::Invalid("package, tag, and target_version are required").into());
    }
    let record = get_registry_by_id(&server, registry_id)
        .await?
        .ok_or(PackageError::NotFound)?;
    let actor = authorize_owner_management(&server, &principal, &record.owner, true).await?;
    let outcome = cells(&server)?
        .command::<SetPackageTag>(
            Address::PackageRegistry(registry_id),
            cell_identity()?,
            SetPackageTagInput {
                package: input.package,
                tag: input.tag,
                target_version: input.target_version,
                expected_revision: input.expected_revision,
                actor,
            },
        )
        .await?
        .output;
    match outcome {
        SetPackageTagOutcome::Updated { .. } => Ok(Json(outcome)),
        SetPackageTagOutcome::TargetNotFound => Err(PackageError::NotFound.into()),
        SetPackageTagOutcome::Conflict { .. } => {
            Err(PackageError::Conflict("package tag revision mismatch").into())
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetPackageYankRequest {
    package: String,
    version: String,
    yanked: bool,
    #[serde(default)]
    reason: Option<String>,
}

async fn set_package_yank_handler(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(registry_id): Path<Uuid>,
    Json(input): Json<SetPackageYankRequest>,
) -> Result<Json<PackageVersionRecord>, ApiPkgError> {
    if input.package.trim().is_empty() || input.version.trim().is_empty() {
        return Err(PackageError::Invalid("package and version are required").into());
    }
    if input
        .reason
        .as_ref()
        .is_some_and(|reason| reason.len() > MAX_YANK_REASON_BYTES)
    {
        return Err(PackageError::Invalid("yank reason is too long").into());
    }
    let record = get_registry_by_id(&server, registry_id)
        .await?
        .ok_or(PackageError::NotFound)?;
    let actor = authorize_owner_management(&server, &principal, &record.owner, true).await?;
    let outcome = cells(&server)?
        .command::<SetPackageYank>(
            Address::PackageRegistry(registry_id),
            cell_identity()?,
            SetPackageYankInput {
                package: input.package,
                version: input.version,
                yanked: input.yanked,
                reason: input.reason,
                actor,
            },
        )
        .await?
        .output;
    match outcome {
        SetPackageYankOutcome::Updated(updated) => Ok(Json(*updated)),
        SetPackageYankOutcome::NotFound => Err(PackageError::NotFound.into()),
        SetPackageYankOutcome::TooLarge => Err(PackageError::Invalid(
            "this reason would make the version's metadata too large; use a shorter one",
        )
        .into()),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PackageVersionQuery {
    package: String,
    version: String,
}

async fn delete_package_version_handler(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(registry_id): Path<Uuid>,
    Query(query): Query<PackageVersionQuery>,
) -> Result<StatusCode, ApiPkgError> {
    let record = get_registry_by_id(&server, registry_id)
        .await?
        .ok_or(PackageError::NotFound)?;
    let actor = authorize_owner_management(&server, &principal, &record.owner, true).await?;
    let deleted = cells(&server)?
        .command::<SoftDeletePackageVersion>(
            Address::PackageRegistry(registry_id),
            cell_identity()?,
            PackageVersionActionInput {
                package: query.package,
                version: query.version,
                actor,
            },
        )
        .await?
        .output;
    if deleted {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(PackageError::NotFound.into())
    }
}

async fn restore_package_version_handler(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(registry_id): Path<Uuid>,
    Query(query): Query<PackageVersionQuery>,
) -> Result<Json<RestorePackageVersionOutcome>, ApiPkgError> {
    let record = get_registry_by_id(&server, registry_id)
        .await?
        .ok_or(PackageError::NotFound)?;
    let actor = authorize_owner_management(&server, &principal, &record.owner, true).await?;
    let outcome = cells(&server)?
        .command::<RestorePackageVersion>(
            Address::PackageRegistry(registry_id),
            cell_identity()?,
            PackageVersionActionInput {
                package: query.package,
                version: query.version,
                actor,
            },
        )
        .await?
        .output;
    match outcome {
        RestorePackageVersionOutcome::Restored(_)
        | RestorePackageVersionOutcome::AlreadyActive(_) => Ok(Json(outcome)),
        RestorePackageVersionOutcome::NotFound => Err(PackageError::NotFound.into()),
        RestorePackageVersionOutcome::WindowExpired => {
            Err(PackageError::Conflict("restore window has expired").into())
        }
        RestorePackageVersionOutcome::IncompleteAssets => {
            Err(PackageError::Conflict("referenced blobs are no longer retained").into())
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UploadAssetQuery {
    package: String,
    version: String,
    filename: String,
    #[serde(default)]
    summary: Option<String>,
    #[serde(default)]
    tag: Option<String>,
}

async fn upload_package_asset_handler(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(registry_id): Path<Uuid>,
    Query(query): Query<UploadAssetQuery>,
    headers: HeaderMap,
    body: Body,
) -> Result<Response, ApiPkgError> {
    let package = query.package.trim().to_owned();
    let version = query.version.trim().to_owned();
    let filename = query.filename.trim().to_owned();
    if [&package, &version, &filename].iter().any(|part| {
        matches!(part.as_str(), "" | "." | "..")
            || part.contains(['/', '\\'])
            || part.chars().any(char::is_control)
    }) {
        return Err(PackageError::Invalid("invalid package, version, or filename").into());
    }
    let record = get_registry_by_id(&server, registry_id)
        .await?
        .ok_or(PackageError::NotFound)?;
    let actor = authorize_owner_management(&server, &principal, &record.owner, true).await?;
    if record.writes_paused {
        return Err(PackageError::Conflict("registry content writes are paused").into());
    }
    if record.short_lived_writers {
        return Err(PackageError::Conflict("publish with a short-lived registry token").into());
    }
    // Other ecosystems need their native parser and publication invariants.
    match record.ecosystem.as_str() {
        crate::packages::ECOSYSTEM_GENERIC => {}
        crate::packages::ECOSYSTEM_MAVEN => {
            protocols::maven::validate_maven_upload(&package, &filename)?
        }
        _ => {
            return Err(
                PackageError::Invalid("publish through the registry's native client").into(),
            );
        }
    }
    let (_reservation, bytes) =
        match protocols::read_upload(&server, &headers, body, MAX_UI_ASSET_UPLOAD_BYTES).await {
            Ok(upload) => upload,
            Err(error) => return Ok(upload_failure(error)),
        };
    let tags = query.tag.into_iter().filter(|t| !t.is_empty()).collect();
    let summary = query.summary.unwrap_or_default();
    let params = protocols::CommitAssetParams {
        package: package.clone(),
        display_name: package,
        version,
        summary: summary.clone(),
        description: summary,
        license: None,
        author: Some(actor.clone()),
        homepage: None,
        metadata_json: None,
        filename,
        media_type: "application/octet-stream".to_owned(),
        asset_metadata_json: None,
        tags,
        allow_multi_asset: true,
    };
    let auth = protocols::AuthorizedProtocol {
        grant: crate::packages::oci::auth::PublishGrant::Owner(principal),
        registry: record,
        actor,
    };
    match protocols::stage_and_commit_asset(&server, &auth, bytes, params).await {
        Ok((outcome, _, _)) => Ok((StatusCode::CREATED, Json(outcome)).into_response()),
        Err(error) => Ok(upload_failure(error)),
    }
}

fn upload_failure(error: protocols::ProtocolError) -> Response {
    let mut response = (
        error.status,
        Json(json!({ "error": { "code": error.code, "message": error.message } })),
    )
        .into_response();
    if error.status == StatusCode::SERVICE_UNAVAILABLE {
        response
            .headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
    }
    response
}
