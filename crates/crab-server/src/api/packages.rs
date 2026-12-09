use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};

use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::StatusCode,
    middleware,
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    app,
    auth::Principal,
    cells::{
        Address,
        package_registry::{
            RegistryRecord, RegistryVisibility, UpdateRegistryPolicyInput,
            blobs::{BlobRecord, BlobStorageKind},
            manifests::{
                ChildKind, ChildManifestMeta, DeleteManifestOrTag, DeleteManifestOrTagInput,
                DeleteOutcome, GetManifestInspectionMeta, GetManifestInspectionMetaInput,
                ImageSummary, ListImageSummaries, ListVersions, ListVersionsInput,
                ListVersionsOutput, ManifestInspectionMeta, ManifestRecord, RestoreManifest,
                RestoreManifestInput, RestoreOutcome, SetAliasOutcome, SetTagAlias,
                SetTagAliasInput, TagAliasView, TagHistoryEntry,
            },
            tokens::{TokenScope, TokenSummary},
        },
        package_registry_catalog::RegistryRoute,
    },
    packages::{
        CreatedRegistryToken, ECOSYSTEM_OCI, PackageError, cell_identity, cells, create_registry,
        create_registry_token, get_registry_by_id, list_owner_registries, list_registry_tokens,
        oci::auth::authorize_owner_management, package_storage, retire_registry,
        revoke_registry_token, update_registry_policy, valid_image_name, valid_sha256_digest,
        valid_tag, xet::XetRecipeSummary,
    },
    server::Server,
};

const MAX_INSPECT_CONFIG_BYTES: usize = 2 * 1024 * 1024;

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

#[derive(Serialize)]
struct RegistriesResponse {
    items: Vec<RegistryRoute>,
    next_slug: Option<String>,
    registries: Vec<RegistryRecord>,
}

async fn list_registries(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(owner): Path<String>,
    Query(query): Query<ListRegistriesQuery>,
) -> Result<Json<RegistriesResponse>, ApiPkgError> {
    let _actor = authorize_owner_management(&server, &principal, &owner, false).await?;
    let page =
        list_owner_registries(&server, &owner, query.after, query.limit.unwrap_or(50)).await?;
    let mut registries = Vec::with_capacity(page.items.len());
    for item in &page.items {
        if let Some(record) = get_registry_by_id(&server, item.registry_id).await? {
            registries.push(record);
        }
    }
    Ok(Json(RegistriesResponse {
        items: page.items,
        next_slug: page.next_slug,
        registries,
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
    summaries: Vec<ImageSummary>,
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
    let summaries = cells(&server)?
        .query::<ListImageSummaries>(Address::PackageRegistry(registry_id), None, ())
        .await?
        .output;
    let images = summaries
        .iter()
        .map(|summary| summary.image.clone())
        .collect();
    Ok(Json(ImagesResponse { images, summaries }))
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
