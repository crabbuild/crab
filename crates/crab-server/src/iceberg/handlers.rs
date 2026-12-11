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
    extract::{Path, Query, State},
    http::StatusCode,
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
    replay::{Key, LIFETIME},
    tree,
};
use crate::{auth::Principal, server::Server};

type Answer = Result<Response, CatalogError>;

/// The routes this catalog serves, as the configuration response lists
/// them for clients that check before calling.
const ENDPOINTS: [&str; 14] = [
    "GET /v1/{prefix}/namespaces",
    "POST /v1/{prefix}/namespaces",
    "GET /v1/{prefix}/namespaces/{namespace}",
    "HEAD /v1/{prefix}/namespaces/{namespace}",
    "DELETE /v1/{prefix}/namespaces/{namespace}",
    "POST /v1/{prefix}/namespaces/{namespace}/properties",
    "GET /v1/{prefix}/namespaces/{namespace}/tables",
    "POST /v1/{prefix}/namespaces/{namespace}/tables",
    "GET /v1/{prefix}/namespaces/{namespace}/tables/{table}",
    "HEAD /v1/{prefix}/namespaces/{namespace}/tables/{table}",
    "POST /v1/{prefix}/namespaces/{namespace}/tables/{table}",
    "DELETE /v1/{prefix}/namespaces/{namespace}/tables/{table}",
    "POST /v1/{prefix}/tables/rename",
    "POST /v1/{prefix}/transactions/commit",
];

fn parse<T: DeserializeOwned>(body: &[u8]) -> Result<T, CatalogError> {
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
    fn table(&self) -> Result<TableName, CatalogError> {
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
}

fn table_result(location: Option<&str>, metadata: &TableMetadata, load: bool) -> Response {
    Json(TableResult {
        metadata_location: location,
        metadata,
        config: load.then(BTreeMap::new),
    })
    .into_response()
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
    Query(query): Query<ConfigQuery>,
) -> Answer {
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
    Ok(Json(json!({
        "defaults": defaults,
        "overrides": {"prefix": names::prefix(repository.id, &reference)},
        "endpoints": ENDPOINTS,
        "idempotency-key-lifetime": LIFETIME,
    }))
    .into_response())
}

#[derive(Deserialize)]
pub(super) struct ParentQuery {
    parent: Option<String>,
}

pub(super) async fn list_namespaces(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(prefix): Path<String>,
    Query(query): Query<ParentQuery>,
) -> Answer {
    let _permit = server.iceberg.admit()?;
    let parent = query
        .parent
        .as_deref()
        .map(Namespace::from_path)
        .transpose()?;
    let catalog = Catalog::open(server, &principal, &prefix).await?;
    let reader = catalog.read().await?;
    let listed = async {
        if let Some(parent) = &parent {
            reader.namespace(parent).await?;
        }
        reader.namespaces(parent.as_ref()).await
    }
    .await;
    let namespaces = reader.finish(listed).await?;
    let namespaces: Vec<_> = namespaces.iter().map(Namespace::levels).collect();
    Ok(Json(json!({ "namespaces": namespaces })).into_response())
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
) -> Answer {
    let _permit = server.iceberg.admit()?;
    let namespace = Namespace::from_path(&namespace)?;
    let catalog = Catalog::open(server, &principal, &prefix).await?;
    let reader = catalog.read().await?;
    let listed = async {
        reader.namespace(&namespace).await?;
        reader.tables(&namespace).await
    }
    .await;
    let tables = reader.finish(listed).await?;
    let identifiers: Vec<_> = tables
        .iter()
        .map(|table| json!({"namespace": table.namespace.levels(), "name": table.name}))
        .collect();
    Ok(Json(json!({ "identifiers": identifiers })).into_response())
}

pub(super) async fn create_table(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    key: Option<Extension<Key>>,
    Path((prefix, namespace)): Path<(String, String)>,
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
                        outcome: Outcome::Staged(metadata),
                    })
                })
                .await?;
            let Outcome::Staged(metadata) = outcome else {
                return Err(unexpected());
            };
            metadata
        } else {
            stage_create(&catalog, &table, &request).await?
        };
        return Ok(table_result(None, &metadata, true));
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
    Ok(table_result(Some(&loaded.location), &loaded.metadata, true))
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
    let checked = async {
        reader.namespace(&table.namespace).await?;
        if reader.file(&tree::pointer_path(table)).await?.is_some() {
            return Err(
                CatalogError::AlreadyExists(format!("Table {table} already exists")).into(),
            );
        }
        Ok(())
    }
    .await;
    reader.finish(checked).await?;
    TableMetadata::create(catalog.repository.id, Uuid::now_v7(), request, now_ms()?)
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
) -> Answer {
    let _permit = server.iceberg.admit()?;
    let (catalog, pointer) = table_pointer(server, &principal, &prefix, &namespace, &name).await?;
    let metadata = catalog.metadata(&pointer).await?;
    Ok(table_result(
        Some(&pointer.metadata_location),
        &metadata,
        true,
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
    Ok(table_result(
        Some(&loaded.location),
        &loaded.metadata,
        false,
    ))
}

/// Drops the table's pointer from the branch. Its files stay in table
/// storage, where other refs and history may still read them, with or
/// without `purgeRequested`.
pub(super) async fn drop_table(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    key: Option<Extension<Key>>,
    Path((prefix, namespace, name)): Path<(String, String, String)>,
) -> Answer {
    let _permit = server.iceberg.admit()?;
    let table = TableName::new(Namespace::from_path(&namespace)?, &name)?;
    let catalog = Catalog::open(server, &principal, &prefix).await?;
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
