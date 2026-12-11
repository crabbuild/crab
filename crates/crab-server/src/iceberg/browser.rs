//! Repository application table routes.

use std::{collections::BTreeMap, sync::Arc};

use axum::{
    Extension, Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, Query, State},
    response::{IntoResponse, Response},
    routing::get,
};
use gix_hash::ObjectId;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use super::{
    Catalog, CatalogError,
    commit::Change,
    handlers::parse,
    metadata::{CreateTable, TableMetadata},
    names::{Namespace, TableName},
    replay::Key,
};
use crate::{app, auth::Principal, server::Server};

const SNAPSHOT_LIMIT: usize = 50;
const MAX_SCHEMA_BYTES: usize = 512 * 1024;

pub(crate) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route("/api/repos/{owner}/{name}/tables", get(browse).post(apply))
        .route(
            "/api/repos/{owner}/{name}/tables/rows",
            get(super::preview::fetch),
        )
        .layer(DefaultBodyLimit::max(64 * 1024))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TableCommand {
    request_id: Uuid,
    reference: String,
    expected_head: String,
    change: TableChange,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum TableChange {
    CreateNamespace {
        namespace: String,
    },
    CreateTable {
        namespace: String,
        name: String,
        schema: Value,
    },
    RenameTable {
        namespace: String,
        name: String,
        destination: String,
    },
    DropTable {
        namespace: String,
        name: String,
    },
}

pub(super) fn namespace(name: &str) -> Result<Namespace, CatalogError> {
    Namespace::new(name.split('.').map(str::to_owned).collect())
}

impl TableChange {
    fn into_change(self) -> Result<Change, CatalogError> {
        match self {
            Self::CreateNamespace { namespace: name } => Ok(Change::CreateNamespace {
                namespace: namespace(&name)?,
                properties: BTreeMap::new(),
            }),
            Self::CreateTable {
                namespace: folder,
                name,
                schema,
            } => Ok(Change::CreateTable {
                table: TableName::new(namespace(&folder)?, &name)?,
                request: Box::new(CreateTable {
                    name,
                    location: None,
                    schema,
                    partition_spec: None,
                    write_order: None,
                    stage_create: false,
                    properties: BTreeMap::new(),
                }),
            }),
            Self::RenameTable {
                namespace: folder,
                name,
                destination,
            } => {
                let folder = namespace(&folder)?;
                Ok(Change::Rename {
                    source: TableName::new(folder.clone(), &name)?,
                    destination: TableName::new(folder, &destination)?,
                })
            }
            Self::DropTable {
                namespace: folder,
                name,
            } => Ok(Change::DropTable(TableName::new(
                namespace(&folder)?,
                &name,
            )?)),
        }
    }
}

async fn apply(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(address): Path<(String, String)>,
    body: Bytes,
) -> Result<Json<serde_json::Value>, Response> {
    let repository =
        app::repository(&server, &principal, &address).map_err(IntoResponse::into_response)?;
    let result = async {
        let _permit = server.iceberg.admit()?;
        if server.s3.is_none() {
            return Err(CatalogError::NotFound(
                "Iceberg is unavailable for this repository".into(),
            ));
        }
        let principal = super::admit(&server, &principal, &repository).await?;
        let request: TableCommand = parse(&body)?;
        if request.request_id.is_nil() {
            return Err(CatalogError::BadRequest("Use a unique request ID".into()));
        }
        let expected = ObjectId::from_hex(request.expected_head.as_bytes())
            .ok()
            .filter(|oid| oid.kind() == gix_hash::Kind::Sha1 && !oid.is_null())
            .ok_or_else(|| {
                CatalogError::BadRequest("Choose a branch at a full Git commit ID".into())
            })?;
        let (reference, _) = crab_s3_gateway::namespace::resolve_reference(&request.reference)
            .map_err(|_| CatalogError::BadRequest("Choose a Git branch".into()))?;
        if reference != request.reference {
            return Err(CatalogError::BadRequest(
                "Use the full Git branch name".into(),
            ));
        }
        let catalog = Catalog {
            server: Arc::clone(&server),
            repository,
            principal,
            reference,
        };
        catalog
            .publish_at(
                request.change.into_change()?,
                Key::browser(request.request_id, &body),
                expected,
            )
            .await?;
        Ok(Json(serde_json::json!({"committed": true})))
    }
    .await;
    result.map_err(IntoResponse::into_response)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    rev: Option<String>,
    namespace: Option<String>,
    table: Option<String>,
}

#[derive(Default, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct IcebergBrowserView {
    connection: Option<IcebergConnection>,
    commit: Option<String>,
    namespaces: Vec<String>,
    tables: Vec<String>,
    table: Option<IcebergTableView>,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct IcebergConnection {
    warehouse: String,
    reference: String,
    s3_endpoint: Option<String>,
    region: &'static str,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct IcebergTableView {
    name: String,
    location: String,
    #[cfg_attr(test, ts(type = "unknown"))]
    schema: Option<Value>,
    current_snapshot: Option<String>,
    snapshot_count: usize,
    snapshots: Vec<IcebergSnapshot>,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct IcebergSnapshot {
    id: String,
    operation: String,
    timestamp_ms: i64,
}

impl IcebergTableView {
    fn new(table: TableName, metadata: TableMetadata) -> Self {
        let schema = metadata.schemas.into_iter().find(|schema| {
            schema["schema-id"].as_i64() == Some(i64::from(metadata.current_schema_id))
        });
        let schema = schema.filter(|value| {
            serde_json::to_vec(value).is_ok_and(|encoded| encoded.len() <= MAX_SCHEMA_BYTES)
        });
        let mut snapshots = metadata.snapshots;
        snapshots.sort_unstable_by_key(|snapshot| {
            std::cmp::Reverse((snapshot.timestamp_ms, snapshot.sequence_number))
        });
        Self {
            name: table.to_string(),
            location: metadata.location,
            schema,
            current_snapshot: metadata.current_snapshot_id.map(|id| id.to_string()),
            snapshot_count: snapshots.len(),
            snapshots: snapshots
                .into_iter()
                .take(SNAPSHOT_LIMIT)
                .map(|snapshot| IcebergSnapshot {
                    id: snapshot.snapshot_id.to_string(),
                    operation: snapshot.operation().to_owned(),
                    timestamp_ms: snapshot.timestamp_ms,
                })
                .collect(),
        }
    }
}

async fn browse(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(address): Path<(String, String)>,
    Query(selection): Query<Selection>,
) -> Response {
    let result = browse_view(server, principal, address, selection).await;
    match result {
        Ok(view) => (
            [(axum::http::header::CACHE_CONTROL, "no-store")],
            Json(view),
        )
            .into_response(),
        Err(error) => error,
    }
}

async fn browse_view(
    server: Arc<Server>,
    principal: Principal,
    address: (String, String),
    selection: Selection,
) -> Result<IcebergBrowserView, Response> {
    let repository =
        app::repository(&server, &principal, &address).map_err(IntoResponse::into_response)?;
    let membership = app::membership(&server, &principal, &repository)
        .await
        .map_err(IntoResponse::into_response)?;
    let Some(s3) = server.s3.as_ref().filter(|_| membership.s3_access) else {
        return Ok(IcebergBrowserView::default());
    };
    let _permit = server
        .iceberg
        .admit()
        .map_err(IntoResponse::into_response)?;
    let resolve = |reference: &str| {
        crab_s3_gateway::namespace::resolve_reference(reference)
            .map(|(reference, _)| reference)
            .map_err(|_| {
                CatalogError::BadRequest("Choose a Git branch, tag, or commit".into())
                    .into_response()
            })
    };
    // Resolve the selected revision with the same grammar as engine configuration.
    let connection_ref = match selection.rev.as_deref() {
        Some(reference) => resolve(reference)?,
        None => repository
            .default_ref()
            .await
            .map_err(super::service_failure)
            .map_err(IntoResponse::into_response)?,
    };
    let mut view = IcebergBrowserView {
        connection: Some(IcebergConnection {
            warehouse: format!(
                "{}/{}/{}",
                repository.config.owner, repository.config.name, connection_ref
            ),
            reference: connection_ref.clone(),
            s3_endpoint: s3
                .url
                .as_ref()
                .map(|value| value.as_str().trim_end_matches('/').to_owned()),
            region: crate::s3::REGION,
        }),
        ..IcebergBrowserView::default()
    };
    if selection.rev.is_none()
        && repository
            .ref_oid(&connection_ref)
            .await
            .map_err(super::service_failure)
            .map_err(IntoResponse::into_response)?
            .is_none()
    {
        return Ok(view);
    }
    let namespace = selection
        .namespace
        .as_ref()
        .map(|name| namespace(name))
        .transpose()
        .map_err(IntoResponse::into_response)?;
    let catalog = Catalog {
        server: Arc::clone(&server),
        repository: Arc::clone(&repository),
        principal: membership.principal,
        reference: connection_ref,
    };
    let reader = catalog.read().await.map_err(IntoResponse::into_response)?;
    view.commit = Some(reader.snapshot.commit_oid().to_string());
    let result = async {
        if let Some(namespace) = namespace.as_ref() {
            reader.namespace(namespace).await?;
            view.tables = reader
                .tables(namespace)
                .await?
                .into_iter()
                .map(|table| table.name)
                .collect();
            if let Some(name) = selection.table.as_deref() {
                let table = TableName::new(namespace.clone(), name)?;
                let pointer = reader.table(&table).await?;
                let metadata = catalog.metadata(&pointer).await?;
                view.table = Some(IcebergTableView::new(table, metadata));
            }
        } else if selection.table.is_some() {
            return Err(CatalogError::BadRequest("Choose a table namespace".into()).into());
        }
        view.namespaces = reader
            .namespaces(namespace.as_ref())
            .await?
            .into_iter()
            .map(|namespace| namespace.to_string())
            .collect();
        Ok(view)
    }
    .await;
    let view = reader
        .finish(result)
        .await
        .map_err(IntoResponse::into_response)?;
    let current = app::membership(&server, &principal, &repository)
        .await
        .map_err(IntoResponse::into_response)?;
    if !current.s3_access || !current.principal.can_read(repository.id) {
        return Err(app::Error::NotFound.into_response());
    }
    Ok(view)
}
