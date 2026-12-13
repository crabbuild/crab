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
    metadata::{CreateTable, Snapshot, TableMetadata},
    names::{Namespace, TableName},
    pagination::{Item, List},
    replay::Key,
};
use crate::{app, auth::Principal, server::Server};

const BROWSE_PAGE_SIZE: usize = 100;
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
    RestoreSnapshot {
        namespace: String,
        name: String,
        snapshot: String,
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
            Self::RestoreSnapshot {
                namespace: folder,
                name,
                snapshot,
            } => Ok(Change::Restore {
                table: TableName::new(namespace(&folder)?, &name)?,
                snapshot: snapshot
                    .parse()
                    .map_err(|_| CatalogError::BadRequest("Choose a retained snapshot".into()))?,
            }),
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

#[derive(Debug, thiserror::Error)]
enum BrowserError {
    #[error(transparent)]
    App(#[from] app::Error),
    #[error(transparent)]
    Catalog(#[from] CatalogError),
}

impl IntoResponse for BrowserError {
    fn into_response(self) -> Response {
        match self {
            Self::App(error) => error.into_response(),
            Self::Catalog(error) => error.into_response(),
        }
    }
}

async fn apply(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(address): Path<(String, String)>,
    body: Bytes,
) -> Result<Json<Value>, BrowserError> {
    let repository = app::repository(&server, &principal, &address)?;
    let _permit = server.iceberg.admit()?;
    if server.s3.is_none() {
        return Err(
            CatalogError::NotFound("Iceberg is unavailable for this repository".into()).into(),
        );
    }
    let principal = super::admit(&server, &principal, &repository).await?;
    let request: TableCommand = parse(&body)?;
    if request.request_id.is_nil() {
        return Err(CatalogError::BadRequest("Use a unique request ID".into()).into());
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
        return Err(CatalogError::BadRequest("Use the full Git branch name".into()).into());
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    rev: Option<String>,
    namespace: Option<String>,
    table: Option<String>,
    snapshot: Option<i64>,
    cursor: Option<String>,
    limit: Option<usize>,
}

#[derive(Default, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct IcebergBrowserView {
    connection: Option<IcebergConnection>,
    commit: Option<String>,
    namespaces: Vec<String>,
    tables: Vec<String>,
    next_cursor: Option<String>,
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
    totals: BTreeMap<String, String>,
    timestamp_ms: i64,
}

impl TableMetadata {
    pub(super) fn browser_snapshot(
        &self,
        requested: Option<i64>,
    ) -> Result<(Option<&Snapshot>, i32), CatalogError> {
        let Some(id) = requested.or(self.current_snapshot_id) else {
            return Ok((None, self.current_schema_id));
        };
        let snapshot = self
            .snapshots
            .iter()
            .find(|snapshot| snapshot.snapshot_id == id)
            .ok_or_else(|| {
                CatalogError::NotFound(format!("Snapshot {id} is unavailable at this Git revision"))
            })?;
        // A schema-only commit does not advance the snapshot. Explicit time travel
        // uses the recorded schema, while ordinary reads see the latest schema.
        let schema_id = requested
            .and(snapshot.schema_id)
            .unwrap_or(self.current_schema_id);
        Ok((Some(snapshot), schema_id))
    }
}

impl IcebergTableView {
    fn new(
        table: TableName,
        metadata: TableMetadata,
        requested: Option<i64>,
    ) -> Result<Self, CatalogError> {
        let (_, schema_id) = metadata.browser_snapshot(requested)?;
        let schema = metadata
            .schemas
            .into_iter()
            .find(|schema| schema["schema-id"].as_i64() == Some(i64::from(schema_id)))
            .ok_or_else(|| {
                CatalogError::BadRequest("The selected Iceberg schema is missing".into())
            })?;
        let schema = serde_json::to_vec(&schema)
            .is_ok_and(|encoded| encoded.len() <= MAX_SCHEMA_BYTES)
            .then_some(schema);
        let mut snapshots = metadata.snapshots;
        snapshots.sort_unstable_by_key(|snapshot| {
            std::cmp::Reverse((snapshot.timestamp_ms, snapshot.sequence_number))
        });
        Ok(Self {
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
                    totals: [
                        "total-data-files",
                        "total-delete-files",
                        "total-records",
                        "total-files-size",
                        "total-position-deletes",
                        "total-equality-deletes",
                    ]
                    .into_iter()
                    .filter_map(|key| {
                        Some((
                            key.to_owned(),
                            snapshot.summary.get(key)?.parse::<u64>().ok()?.to_string(),
                        ))
                    })
                    .collect(),
                    timestamp_ms: snapshot.timestamp_ms,
                })
                .collect(),
        })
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
        Err(error) => error.into_response(),
    }
}

async fn browse_view(
    server: Arc<Server>,
    principal: Principal,
    address: (String, String),
    selection: Selection,
) -> Result<IcebergBrowserView, BrowserError> {
    let repository = app::repository(&server, &principal, &address)?;
    let membership = app::membership(&server, &principal, &repository).await?;
    let Some(s3) = server.s3.as_ref().filter(|_| membership.s3_access) else {
        return Ok(IcebergBrowserView::default());
    };
    let _permit = server.iceberg.admit()?;
    let resolve = |reference: &str| {
        crab_s3_gateway::namespace::resolve_reference(reference)
            .map(|(reference, _)| reference)
            .map_err(|_| CatalogError::BadRequest("Choose a Git branch, tag, or commit".into()))
    };
    if selection.snapshot.is_some() && selection.table.is_none() {
        return Err(CatalogError::BadRequest("Choose a table for the snapshot".into()).into());
    }
    // Resolve the selected revision with the same grammar as engine configuration.
    let connection_ref = match selection.rev.as_deref() {
        Some(reference) => resolve(reference)?,
        None => repository
            .default_ref()
            .await
            .map_err(super::service_failure)?,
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
        && selection.cursor.is_none()
        && repository
            .ref_oid(&connection_ref)
            .await
            .map_err(super::service_failure)?
            .is_none()
    {
        return Ok(view);
    }
    let namespace = selection
        .namespace
        .as_ref()
        .map(|name| namespace(name))
        .transpose()?;
    let catalog = Catalog {
        server: Arc::clone(&server),
        repository: Arc::clone(&repository),
        principal: membership.principal,
        reference: connection_ref,
    };
    if let Some(name) = selection.table.as_deref() {
        let namespace =
            namespace.ok_or_else(|| CatalogError::BadRequest("Choose a table namespace".into()))?;
        let table = TableName::new(namespace, name)?;
        let reader = catalog.read().await?;
        view.commit = Some(reader.snapshot.commit_oid().to_string());
        let result = async {
            reader.namespace(&table.namespace).await?;
            let pointer = reader.table(&table).await?;
            let metadata = catalog.metadata(&pointer).await?;
            Ok(IcebergTableView::new(table, metadata, selection.snapshot)?)
        }
        .await;
        view.table = Some(reader.finish(result).await?);
    } else {
        let size = selection
            .limit
            .unwrap_or(BROWSE_PAGE_SIZE)
            .min(BROWSE_PAGE_SIZE);
        if size == 0 {
            return Err(CatalogError::BadRequest("limit must be positive".into()).into());
        }
        let page = catalog
            .page(
                List::Children(namespace.as_ref()),
                selection.cursor.as_deref(),
                size,
                true,
            )
            .await?;
        view.commit = Some(page.commit);
        view.next_cursor = page.next;
        for item in page.items {
            match item {
                Item::Namespace(namespace) => view.namespaces.push(namespace.to_string()),
                Item::Table(table) => view.tables.push(table.name),
            }
        }
    }
    let current = app::membership(&server, &principal, &repository).await?;
    if !current.s3_access || !current.principal.can_read(repository.id) {
        return Err(app::Error::NotFound.into());
    }
    Ok(view)
}
