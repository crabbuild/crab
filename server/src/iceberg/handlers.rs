//! Iceberg REST catalog routes.
//!
//! Each handler admits the request, opens the catalog its prefix binds, and
//! either reads the ref or publishes one change. Bodies are parsed here so a
//! malformed request answers with an Iceberg error.

use std::{
    collections::BTreeMap,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use axum::{
    Extension, Json,
    body::Bytes,
    extract::{Path, Query, State, rejection::QueryRejection},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::json;
use uuid::Uuid;

use super::{
    Catalog, CatalogError,
    commit::{Change, Loaded, Outcome, TableCommit},
    metadata::{CreateTable, Requirement, TableMetadata, Update},
    names::{self, Namespace, TableName},
    pagination::{self, List},
    replay::{Key, LIFETIME},
    tree,
};
use crate::{
    auth::Principal,
    s3::delegation::{self, StorageCredential},
    server::Server,
};

type Answer = Result<Response, CatalogError>;

// Axum's default query rejection is plain text. Iceberg clients expect an
// error envelope even when decoding fails before the handler can run.
pub(super) type Parameters<T> = Result<Query<T>, QueryRejection>;

impl From<QueryRejection> for CatalogError {
    fn from(_: QueryRejection) -> Self {
        Self::BadRequest("Invalid Iceberg catalog query parameters".into())
    }
}

/// The routes this catalog serves, as the configuration response lists
/// them for clients that check before calling.
const ENDPOINTS: [&str; 16] = [
    "GET /v1/{prefix}/namespaces",
    "POST /v1/{prefix}/namespaces",
    "GET /v1/{prefix}/namespaces/{namespace}",
    "HEAD /v1/{prefix}/namespaces/{namespace}",
    "DELETE /v1/{prefix}/namespaces/{namespace}",
    "POST /v1/{prefix}/namespaces/{namespace}/properties",
    "GET /v1/{prefix}/namespaces/{namespace}/tables",
    "POST /v1/{prefix}/namespaces/{namespace}/tables",
    "POST /v1/{prefix}/namespaces/{namespace}/register",
    "GET /v1/{prefix}/namespaces/{namespace}/tables/{table}",
    "GET /v1/{prefix}/namespaces/{namespace}/tables/{table}/credentials",
    "HEAD /v1/{prefix}/namespaces/{namespace}/tables/{table}",
    "POST /v1/{prefix}/namespaces/{namespace}/tables/{table}",
    "DELETE /v1/{prefix}/namespaces/{namespace}/tables/{table}",
    "POST /v1/{prefix}/tables/rename",
    "POST /v1/{prefix}/transactions/commit",
];

pub(super) fn parse<T: DeserializeOwned>(body: &[u8]) -> Result<T, CatalogError> {
    serde_json::from_slice(body)
        .map_err(|error| CatalogError::BadRequest(format!("Invalid request body: {error}")))
}

fn unexpected() -> CatalogError {
    CatalogError::Internal("The change produced an unexpected result".to_owned())
}

fn now_ms() -> Result<i64, CatalogError> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|now| i64::try_from(now.as_millis()).ok())
        .ok_or_else(|| CatalogError::Internal("The server clock is invalid".to_owned()))
}

/// A `TableIdentifier`.
#[derive(Deserialize)]
pub(super) struct Identifier {
    namespace: Vec<String>,
    name: String,
}

impl Identifier {
    pub(super) fn table(&self) -> Result<TableName, CatalogError> {
        TableName::new(Namespace::new(self.namespace.clone())?, &self.name)
    }
}

/// A `LoadTableResult`, or with no `config`, a `CommitTableResponse`.
#[derive(Serialize)]
#[serde(rename_all = "kebab-case")]
struct TableResult<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    metadata_location: Option<&'a str>,
    metadata: &'a TableMetadata,
    #[serde(skip_serializing_if = "Option::is_none")]
    config: Option<BTreeMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    storage_credentials: Option<[StorageCredential; 1]>,
}

fn private_response(json: impl Serialize) -> Response {
    ([(header::CACHE_CONTROL, "private, no-store")], Json(json)).into_response()
}

async fn credentials(
    catalog: &Catalog,
    metadata: &TableMetadata,
) -> Result<StorageCredential, CatalogError> {
    let (repo, principal) = catalog.current_access().await?;
    let write = if catalog.branch().is_ok() {
        match super::writable(&catalog.server, &principal, &repo).await {
            Ok(()) => true,
            Err(CatalogError::Forbidden(_)) => false,
            Err(error) => return Err(error),
        }
    } else {
        false
    };
    let result = delegation::issue(
        &catalog.server,
        &principal,
        repo.id,
        metadata.table_uuid,
        &metadata.location,
        write,
    );
    let operation = if write {
        "issue_write_credentials"
    } else {
        "issue_read_credentials"
    };
    catalog.audit(operation, Some(metadata.table_uuid), result.is_ok());
    result
}

async fn load_result(
    catalog: &Catalog,
    headers: &HeaderMap,
    location: Option<&str>,
    metadata: &TableMetadata,
) -> Answer {
    let vended = headers
        .get_all("x-iceberg-access-delegation")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|value| value.trim() == "vended-credentials");
    let mut config = BTreeMap::new();
    let storage_credentials = if vended {
        let credential = credentials(catalog, metadata).await?;
        if location.is_none() {
            // A staged create has no metadata file from which to match a storage prefix.
            config.clone_from(&credential.config);
        }
        Some([credential])
    } else {
        None
    };
    Ok(private_response(TableResult {
        metadata_location: location,
        metadata,
        config: Some(config),
        storage_credentials,
    }))
}

fn saved_table(loaded: &Loaded) -> Answer {
    Ok(private_response(TableResult {
        metadata_location: Some(&loaded.location),
        metadata: &loaded.metadata,
        config: Some(BTreeMap::new()),
        storage_credentials: None,
    }))
}

fn single(outcome: Outcome) -> Result<Loaded, CatalogError> {
    let Outcome::Tables(tables) = outcome else {
        return Err(unexpected());
    };
    let [loaded] = <[Loaded; 1]>::try_from(tables).map_err(|_| unexpected())?;
    Ok(loaded)
}

#[derive(Deserialize)]
pub(super) struct ConfigQuery {
    warehouse: Option<String>,
}

/// Binds a client to `<owner>/<repository>/<ref>`.
pub(super) async fn config(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    parameters: Parameters<ConfigQuery>,
) -> Answer {
    let Query(query) = parameters?;
    let _permit = server.iceberg.admit()?;
    let warehouse = query.warehouse.unwrap_or_default();
    let invalid = || {
        CatalogError::BadRequest(
            "Set the warehouse to <owner>/<repository>/<ref>, such as acme/datasets/main"
                .to_owned(),
        )
    };
    let (owner, rest) = warehouse.split_once('/').ok_or_else(invalid)?;
    let (name, reference) = rest.split_once('/').ok_or_else(invalid)?;
    if owner.is_empty() || name.is_empty() {
        return Err(invalid());
    }
    let (reference, _) = crab_s3_gateway::namespace::resolve_reference(reference)
        .map_err(|_| CatalogError::BadRequest(format!("{reference} is not a valid ref")))?;
    let repository = server
        .repositories
        .get(&(owner.to_owned(), name.to_owned()))
        .ok_or_else(super::missing_repository)?;
    super::admit(&server, &principal, &repository).await?;
    let mut defaults = BTreeMap::from([
        ("client.region", crate::s3::REGION.to_owned()),
        ("s3.path-style-access", "true".to_owned()),
        ("s3.region", crate::s3::REGION.to_owned()),
    ]);
    if let Some(url) = server.s3.as_ref().and_then(|s3| s3.url.as_ref()) {
        defaults.insert("s3.endpoint", url.as_str().trim_end_matches('/').to_owned());
    }
    let endpoints: Vec<_> = ENDPOINTS
        .into_iter()
        .chain(super::views::ENDPOINTS)
        .collect();
    Ok(Json(json!({
        "defaults": defaults,
        "overrides": {"prefix": names::prefix(repository.id, &reference)},
        "endpoints": endpoints,
        "idempotency-key-lifetime": LIFETIME,
    }))
    .into_response())
}

pub(super) async fn list_namespaces(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(prefix): Path<String>,
    parameters: Parameters<pagination::Query>,
) -> Answer {
    let Query(query) = parameters?;
    let _permit = server.iceberg.admit()?;
    let parent = query
        .parent
        .as_deref()
        .map(Namespace::from_path)
        .transpose()?;
    let catalog = Catalog::open(server, &principal, &prefix).await?;
    let response = catalog
        .list(List::Namespaces(parent.as_ref()), query)
        .await?;
    Ok(Json(response).into_response())
}

#[derive(Deserialize)]
struct CreateNamespaceRequest {
    namespace: Vec<String>,
    #[serde(default)]
    properties: BTreeMap<String, String>,
}

pub(super) async fn create_namespace(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    key: Option<Extension<Key>>,
    Path(prefix): Path<String>,
    body: Bytes,
) -> Answer {
    let _permit = server.iceberg.admit()?;
    let request: CreateNamespaceRequest = parse(&body)?;
    let namespace = Namespace::new(request.namespace)?;
    let catalog = Catalog::open(server, &principal, &prefix).await?;
    let outcome = catalog
        .publish(
            Change::CreateNamespace {
                namespace: namespace.clone(),
                properties: request.properties,
            },
            key.map(|Extension(key)| key),
        )
        .await?;
    let Outcome::Namespace(properties) = outcome else {
        return Err(unexpected());
    };
    Ok(Json(json!({"namespace": namespace.levels(), "properties": properties})).into_response())
}

async fn namespace_properties(
    server: Arc<Server>,
    principal: &Principal,
    prefix: &str,
    namespace: &str,
) -> Result<(Namespace, BTreeMap<String, String>), CatalogError> {
    let namespace = Namespace::from_path(namespace)?;
    let catalog = Catalog::open(server, principal, prefix).await?;
    let reader = catalog.read().await?;
    let marker = reader.namespace(&namespace).await;
    let marker = reader.finish(marker).await?;
    Ok((namespace, marker.properties))
}

pub(super) async fn load_namespace(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((prefix, namespace)): Path<(String, String)>,
) -> Answer {
    let _permit = server.iceberg.admit()?;
    let (namespace, properties) =
        namespace_properties(server, &principal, &prefix, &namespace).await?;
    Ok(Json(json!({"namespace": namespace.levels(), "properties": properties})).into_response())
}

pub(super) async fn namespace_exists(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((prefix, namespace)): Path<(String, String)>,
) -> Answer {
    let _permit = server.iceberg.admit()?;
    namespace_properties(server, &principal, &prefix, &namespace).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

pub(super) async fn drop_namespace(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    key: Option<Extension<Key>>,
    Path((prefix, namespace)): Path<(String, String)>,
) -> Answer {
    let _permit = server.iceberg.admit()?;
    let namespace = Namespace::from_path(&namespace)?;
    let catalog = Catalog::open(server, &principal, &prefix).await?;
    catalog
        .publish(
            Change::DropNamespace(namespace),
            key.map(|Extension(key)| key),
        )
        .await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

#[derive(Deserialize)]
struct UpdateNamespaceRequest {
    #[serde(default)]
    removals: Vec<String>,
    #[serde(default)]
    updates: BTreeMap<String, String>,
}

pub(super) async fn update_namespace(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    key: Option<Extension<Key>>,
    Path((prefix, namespace)): Path<(String, String)>,
    body: Bytes,
) -> Answer {
    let _permit = server.iceberg.admit()?;
    let request: UpdateNamespaceRequest = parse(&body)?;
    let namespace = Namespace::from_path(&namespace)?;
    let catalog = Catalog::open(server, &principal, &prefix).await?;
    let outcome = catalog
        .publish(
            Change::UpdateNamespace {
                namespace,
                removals: request.removals,
                updates: request.updates,
            },
            key.map(|Extension(key)| key),
        )
        .await?;
    let Outcome::Properties {
        updated,
        removed,
        missing,
    } = outcome
    else {
        return Err(unexpected());
    };
    Ok(Json(json!({"updated": updated, "removed": removed, "missing": missing})).into_response())
}

pub(super) async fn list_tables(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((prefix, namespace)): Path<(String, String)>,
    parameters: Parameters<pagination::Query>,
) -> Answer {
    let Query(query) = parameters?;
    let _permit = server.iceberg.admit()?;
    let namespace = Namespace::from_path(&namespace)?;
    let catalog = Catalog::open(server, &principal, &prefix).await?;
    let response = catalog.list(List::Tables(&namespace), query).await?;
    Ok(Json(response).into_response())
}

pub(super) async fn create_table(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    key: Option<Extension<Key>>,
    Path((prefix, namespace)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Answer {
    let _permit = server.iceberg.admit()?;
    let request: CreateTable = parse(&body)?;
    let table = TableName::new(Namespace::from_path(&namespace)?, &request.name)?;
    let catalog = Catalog::open(server, &principal, &prefix).await?;
    if request.stage_create {
        let metadata = if let Some(Extension(key)) = key {
            let branch = catalog.branch()?.to_owned();
            super::writable(&catalog.server, &catalog.principal, &catalog.repository).await?;
            let actor = crate::app::actor(&catalog.principal).map_err(super::app_failure)?;
            let outcome = catalog
                .publish_replayable(key, &branch, &actor, async {
                    let metadata = stage_create(&catalog, &table, &request).await?;
                    Ok(super::commit::Built {
                        commit: None,
                        outcome: Outcome::Staged(Box::new(metadata)),
                    })
                })
                .await?;
            let Outcome::Staged(metadata) = outcome else {
                return Err(unexpected());
            };
            *metadata
        } else {
            stage_create(&catalog, &table, &request).await?
        };
        return load_result(&catalog, &headers, None, &metadata).await;
    }
    let outcome = catalog
        .publish(
            Change::CreateTable {
                table,
                request: Box::new(request),
            },
            key.map(|Extension(key)| key),
        )
        .await?;
    let loaded = single(outcome)?;
    saved_table(&loaded)
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct RegisterTable {
    name: String,
    metadata_location: String,
    #[serde(default)]
    overwrite: bool,
}

pub(super) async fn register_table(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    key: Option<Extension<Key>>,
    Path((prefix, namespace)): Path<(String, String)>,
    body: Bytes,
) -> Answer {
    let _permit = server.iceberg.admit()?;
    let request: RegisterTable = parse(&body)?;
    let table = TableName::new(Namespace::from_path(&namespace)?, &request.name)?;
    let catalog = Catalog::open(server, &principal, &prefix).await?;
    if request.overwrite {
        return Err(CatalogError::BadRequest(
            "Registration requires a new table name".into(),
        ));
    }
    let pointer = tree::Pointer::from_location(catalog.repository.id, &request.metadata_location)
        .ok_or_else(|| {
        CatalogError::BadRequest(
            "Register a canonical metadata file in this repository's table bucket".into(),
        )
    })?;
    let outcome = catalog
        .publish(
            Change::Register { table, pointer },
            key.map(|Extension(key)| key),
        )
        .await?;
    let loaded = single(outcome)?;
    saved_table(&loaded)
}

/// A staged create stores nothing. It returns the metadata of a table at a
/// new location; the engine writes its files there and lands the table with
/// an `assert-create` commit.
async fn stage_create(
    catalog: &Catalog,
    table: &TableName,
    request: &CreateTable,
) -> Result<TableMetadata, CatalogError> {
    catalog.branch()?;
    super::writable(&catalog.server, &catalog.principal, &catalog.repository).await?;
    let reader = catalog.read().await?;
    let checked = reader.vacant_name(table).await;
    reader.finish(checked).await?;
    TableMetadata::create(catalog.repository.id, Uuid::now_v7(), request, now_ms()?)
        .map_err(Into::into)
}

async fn table_pointer(
    server: Arc<Server>,
    principal: &Principal,
    prefix: &str,
    namespace: &str,
    name: &str,
) -> Result<(Catalog, tree::Pointer), CatalogError> {
    let table = TableName::new(Namespace::from_path(namespace)?, name)?;
    let catalog = Catalog::open(server, principal, prefix).await?;
    let reader = catalog.read().await?;
    let pointer = reader.table(&table).await;
    let pointer = reader.finish(pointer).await?;
    Ok((catalog, pointer))
}

pub(super) async fn load_table(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((prefix, namespace, name)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Answer {
    let _permit = server.iceberg.admit()?;
    let (catalog, pointer) = table_pointer(server, &principal, &prefix, &namespace, &name).await?;
    let metadata = catalog.metadata(&pointer).await?;
    let result = load_result(
        &catalog,
        &headers,
        Some(&pointer.metadata_location),
        &metadata,
    )
    .await;
    catalog.audit("load_table", Some(metadata.table_uuid), result.is_ok());
    result
}

pub(super) async fn load_credentials(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((prefix, namespace, name)): Path<(String, String, String)>,
) -> Answer {
    let _permit = server.iceberg.admit()?;
    let (catalog, pointer) = table_pointer(server, &principal, &prefix, &namespace, &name).await?;
    let metadata = catalog.metadata(&pointer).await?;
    Ok(private_response(
        json!({"storage-credentials": [credentials(&catalog, &metadata).await?]}),
    ))
}

pub(super) async fn table_exists(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((prefix, namespace, name)): Path<(String, String, String)>,
) -> Answer {
    let _permit = server.iceberg.admit()?;
    table_pointer(server, &principal, &prefix, &namespace, &name).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// A `CommitTableRequest`.
#[derive(Deserialize)]
struct CommitTableRequest {
    #[serde(default)]
    identifier: Option<Identifier>,
    #[serde(default)]
    requirements: Vec<Requirement>,
    #[serde(default)]
    updates: Vec<Update>,
}

pub(super) async fn commit_table(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    key: Option<Extension<Key>>,
    Path((prefix, namespace, name)): Path<(String, String, String)>,
    body: Bytes,
) -> Answer {
    let _permit = server.iceberg.admit()?;
    let request: CommitTableRequest = parse(&body)?;
    let table = TableName::new(Namespace::from_path(&namespace)?, &name)?;
    if let Some(identifier) = &request.identifier
        && identifier.table()? != table
    {
        return Err(CatalogError::BadRequest(
            "The body names another table than the path".to_owned(),
        ));
    }
    let catalog = Catalog::open(server, &principal, &prefix).await?;
    let outcome = catalog
        .publish(
            Change::Commit(vec![TableCommit {
                table,
                requirements: request.requirements,
                updates: request.updates,
            }]),
            key.map(|Extension(key)| key),
        )
        .await?;
    let loaded = single(outcome)?;
    Ok(Json(TableResult {
        metadata_location: Some(&loaded.location),
        metadata: &loaded.metadata,
        config: None,
        storage_credentials: None,
    })
    .into_response())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct DropTableQuery {
    #[serde(default, deserialize_with = "purge_flag")]
    purge_requested: bool,
}

// PyIceberg sends Python booleans as True and False in the query string.
fn purge_flag<'de, D: serde::Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    let flag = String::deserialize(d)?;
    if flag.eq_ignore_ascii_case("true") {
        Ok(true)
    } else if flag.eq_ignore_ascii_case("false") {
        Ok(false)
    } else {
        Err(serde::de::Error::custom(
            "Expected a boolean purgeRequested flag",
        ))
    }
}

/// Removes only the branch pointer. Other Git revisions can still need the files.
pub(super) async fn drop_table(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    key: Option<Extension<Key>>,
    Path((prefix, namespace, name)): Path<(String, String, String)>,
    parameters: Parameters<DropTableQuery>,
) -> Answer {
    let _permit = server.iceberg.admit()?;
    let table = TableName::new(Namespace::from_path(&namespace)?, &name)?;
    let catalog = Catalog::open(server, &principal, &prefix).await?;
    if parameters?.0.purge_requested {
        return Err(CatalogError::BadRequest(
            "Table purge is unsupported because Git history may retain files. Drop without purgeRequested to remove only the branch pointer.".into(),
        ));
    }
    catalog
        .publish(Change::DropTable(table), key.map(|Extension(key)| key))
        .await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

#[derive(Deserialize)]
struct RenameRequest {
    source: Identifier,
    destination: Identifier,
}

pub(super) async fn rename_table(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    key: Option<Extension<Key>>,
    Path(prefix): Path<String>,
    body: Bytes,
) -> Answer {
    let _permit = server.iceberg.admit()?;
    let request: RenameRequest = parse(&body)?;
    let change = Change::Rename {
        source: request.source.table()?,
        destination: request.destination.table()?,
    };
    let catalog = Catalog::open(server, &principal, &prefix).await?;
    catalog
        .publish(change, key.map(|Extension(key)| key))
        .await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct TransactionRequest {
    table_changes: Vec<CommitTableRequest>,
}

/// Commits changes to several tables as one Git commit: all land or none.
pub(super) async fn commit_transaction(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    key: Option<Extension<Key>>,
    Path(prefix): Path<String>,
    body: Bytes,
) -> Answer {
    let _permit = server.iceberg.admit()?;
    let request: TransactionRequest = parse(&body)?;
    let commits = request
        .table_changes
        .into_iter()
        .map(|change| {
            let identifier = change.identifier.ok_or_else(|| {
                CatalogError::BadRequest("Each table change needs an identifier".to_owned())
            })?;
            Ok(TableCommit {
                table: identifier.table()?,
                requirements: change.requirements,
                updates: change.updates,
            })
        })
        .collect::<Result<Vec<_>, CatalogError>>()?;
    if commits.is_empty() {
        return Err(CatalogError::BadRequest(
            "A transaction needs at least one table change".to_owned(),
        ));
    }
    let catalog = Catalog::open(server, &principal, &prefix).await?;
    catalog
        .publish(Change::Transaction(commits), key.map(|Extension(key)| key))
        .await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}
