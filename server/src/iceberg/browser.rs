//! Repository application table routes.

use std::{collections::BTreeMap, sync::Arc};

use axum::{
    Extension, Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, MatchedPath, Path, Query, Request, State},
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

const BROWSE_PAGE_SIZE: usize = super::search::PAGE_SIZE;
const SNAPSHOT_LIMIT: usize = 50;
const MAX_SCHEMA_BYTES: usize = 512 * 1024;

const QUERY: &str = "/api/repos/{owner}/{name}/tables/query";
const HISTORY: &str = "/api/repos/{owner}/{name}/tables/queries";
const JOB: &str = "/api/repos/{owner}/{name}/tables/queries/{id}";
const COMPARE: &str = "/api/repos/{owner}/{name}/tables/compare";

pub(crate) fn is_query(request: &Request) -> bool {
    request
        .extensions()
        .get::<MatchedPath>()
        .is_some_and(|path| {
            (request.method() == axum::http::Method::POST
                && matches!(path.as_str(), QUERY | COMPARE))
                || (matches!(
                    *request.method(),
                    axum::http::Method::PUT | axum::http::Method::DELETE
                ) && path.as_str() == HISTORY)
                || (request.method() == axum::http::Method::DELETE
                    && matches!(path.as_str(), COMPARE | JOB))
        })
}

pub(crate) fn routes() -> Router<Arc<Server>> {
    let routes = Router::new()
        .route("/api/repos/{owner}/{name}/tables", get(browse).post(apply))
        .route(
            "/api/repos/{owner}/{name}/tables/rows",
            get(super::preview::fetch),
        );
    let routes = routes.route(QUERY, axum::routing::post(super::query::execute));
    let routes = routes.route(
        COMPARE,
        get(super::query::compare::read)
            .post(super::query::compare::start)
            .delete(super::query::compare::read),
    );
    let routes = routes.route(
        "/api/repos/{owner}/{name}/tables/compute",
        get(super::query::access::manage).put(super::query::access::manage),
    );
    let routes = routes.route(
        HISTORY,
        get(super::query::history::read)
            .put(super::query::history::read)
            .delete(super::query::history::read),
    );
    let routes = routes.route(
        JOB,
        get(super::query::jobs::handle).delete(super::query::jobs::handle),
    );
    routes.layer(DefaultBodyLimit::max(64 * 1024))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TableCommand {
    request_id: Uuid,
    reference: String,
    expected_head: String,
    change: TableChange,
    #[serde(default)]
    preview: bool,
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
    EvolveSchema {
        namespace: String,
        name: String,
        patches: Vec<super::metadata::evolution::Patch>,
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
            Self::EvolveSchema {
                namespace: folder,
                name,
                patches,
            } => Ok(Change::Evolve {
                table: TableName::new(namespace(&folder)?, &name)?,
                patches,
            }),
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
    let change = request.change.into_change()?;
    if request.preview {
        let schema_id = catalog.preview_edit(&change, expected).await?;
        return Ok(Json(
            serde_json::json!({"committed":false, "schema_id":schema_id}),
        ));
    }
    catalog
        .publish_at(change, Key::browser(request.request_id, &body), expected)
        .await?;
    Ok(Json(serde_json::json!({"committed": true})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    find: Option<String>,
    rev: Option<String>,
    namespace: Option<String>,
    table: Option<String>,
    snapshot: Option<i64>,
    #[serde(default)]
    snapshot_offset: usize,
    cursor: Option<String>,
    limit: Option<usize>,
}

#[derive(Default, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct IcebergBrowserView {
    can_compute: bool,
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
    uuid: Uuid,
    alerts: usize,
    sql_restricted: bool,
    name: String,
    location: String,
    format_version: u8,
    schema_id: i32,
    #[cfg_attr(test, ts(type = "unknown"))]
    schema: Option<Value>,
    current_snapshot: Option<String>,
    snapshot_count: usize,
    snapshots: Vec<IcebergSnapshot>,
    snapshot_context: Vec<IcebergSnapshot>,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct IcebergSnapshot {
    id: String,
    operation: String,
    totals: BTreeMap<String, String>,
    timestamp_ms: i64,
}

impl From<&Snapshot> for IcebergSnapshot {
    fn from(snapshot: &Snapshot) -> Self {
        IcebergSnapshot {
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
        }
    }
}

impl IcebergTableView {
    fn new(
        table: TableName,
        metadata: TableMetadata,
        requested: Option<i64>,
        offset: usize,
    ) -> Result<Self, CatalogError> {
        let (_, schema_id) = metadata.select_snapshot(requested)?;
        let mut snapshots: Vec<_> = metadata.snapshots.iter().collect();
        // A restored main ref can be older than the first page. Keep comparison
        // totals separate so the page length and continuation offset stay exact.
        snapshots.sort_unstable_by_key(|s| {
            std::cmp::Reverse((s.timestamp_ms, s.sequence_number, s.snapshot_id))
        });
        if offset > 0 && offset >= snapshots.len() {
            return Err(CatalogError::BadRequest(
                "Snapshot page is out of range".into(),
            ));
        }
        let snapshot_context = if offset == 0 {
            snapshots
                .iter()
                .skip(SNAPSHOT_LIMIT)
                .copied()
                .filter(|s| {
                    let id = Some(s.snapshot_id);
                    id == metadata.current_snapshot_id || id == requested
                })
                .map(IcebergSnapshot::from)
                .collect()
        } else {
            Vec::new()
        };
        // History continuations only need snapshot metadata.
        let schema = if offset == 0 {
            let schema = metadata
                .schemas
                .into_iter()
                .find(|schema| schema["schema-id"].as_i64() == Some(i64::from(schema_id)))
                .ok_or_else(|| {
                    CatalogError::BadRequest("The selected Iceberg schema is missing".into())
                })?;
            serde_json::to_vec(&schema)
                .is_ok_and(|encoded| encoded.len() <= MAX_SCHEMA_BYTES)
                .then_some(schema)
        } else {
            None
        };
        Ok(Self {
            uuid: metadata.table_uuid,
            alerts: 0,
            sql_restricted: false,
            name: table.to_string(),
            location: metadata.location,
            format_version: metadata.format_version,
            schema_id,
            schema,
            current_snapshot: metadata.current_snapshot_id.map(|id| id.to_string()),
            snapshot_count: snapshots.len(),
            snapshots: snapshots
                .into_iter()
                .skip(offset)
                .take(SNAPSHOT_LIMIT)
                .map(IcebergSnapshot::from)
                .collect(),
            snapshot_context,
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
    if selection.snapshot_offset > 0
        && (selection.table.is_none() || connection_ref.starts_with("refs/"))
    {
        return Err(CatalogError::BadRequest(
            "Choose a table at a full commit ID for snapshot history".into(),
        )
        .into());
    }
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
    if let Some(query) = selection.find {
        if namespace.is_some() || selection.table.is_some() || selection.rev.is_none() {
            return Err(
                CatalogError::BadRequest("Search the catalog at a full commit ID".into()).into(),
            );
        }
        let limit = selection
            .limit
            .unwrap_or(BROWSE_PAGE_SIZE)
            .min(BROWSE_PAGE_SIZE);
        (view.tables, view.next_cursor) = catalog
            .find_tables(&query, selection.cursor.as_deref(), limit)
            .await?;
        view.commit = Some(catalog.reference.clone());
    } else if let Some(name) = selection.table.as_deref() {
        let namespace =
            namespace.ok_or_else(|| CatalogError::BadRequest("Choose a table namespace".into()))?;
        let table = TableName::new(namespace, name)?;
        let reader = catalog.read().await?;
        view.commit = Some(reader.snapshot.commit_oid().to_string());
        let result = async {
            reader.namespace(&table.namespace).await?;
            let pointer = reader.table(&table).await?;
            let metadata = catalog.metadata(&pointer).await?;
            Ok(IcebergTableView::new(
                table,
                metadata,
                selection.snapshot,
                selection.snapshot_offset,
            )?)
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
    if let Some(table) = &mut view.table {
        view.can_compute = super::query::access::allowed(&server, &repository, &current).await?;
        if view.can_compute && selection.snapshot_offset == 0 {
            let scope = super::maintenance::scope(&repository);
            let admin = current.principal.can_admin(repository.id);
            let summary =
                super::query::read::<crate::cells::repository::iceberg_controls::Overview>(
                    &server,
                    &repository,
                    (scope, vec![table.uuid], admin),
                )
                .await?;
            table.alerts = summary.alerts;
            table.sql_restricted = summary.restricted;
            view.can_compute &= !summary.restricted;
        }
    }
    Ok(view)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn history_pages_keep_restored_and_selected_totals_without_skipping_ties() {
        let table = TableName::new(namespace("analytics").unwrap(), "events").unwrap();
        let request = serde_json::from_value(json!({
            "name":"events", "schema":{"type":"struct","fields":[
                {"id":1,"name":"id","type":"long","required":true}
            ]}
        }))
        .unwrap();
        let mut metadata =
            TableMetadata::create(Uuid::now_v7(), Uuid::now_v7(), &request, 1).unwrap();
        metadata.current_snapshot_id = Some(1);
        metadata.snapshots = (1..=52)
            .map(|id| {
                serde_json::from_value(json!({
                    "snapshot-id":id, "timestamp-ms":1, "manifest-list":"manifest",
                    "summary":{"operation":"append","total-records":"9007199254740993"}
                }))
                .unwrap()
            })
            .collect();
        let first = IcebergTableView::new(table.clone(), metadata.clone(), Some(2), 0).unwrap();
        assert_eq!(first.snapshots.len(), 50);
        assert_eq!(first.snapshots.last().unwrap().id, "3");
        assert_eq!(first.snapshot_context.len(), 2);
        assert_eq!(
            first.snapshot_context[0].totals["total-records"],
            "9007199254740993"
        );
        let last = IcebergTableView::new(table, metadata, None, 50).unwrap();
        assert_eq!(last.snapshots.len(), 2);
        assert_eq!(last.snapshots[0].id, "2");
        assert_eq!(last.snapshots[1].id, "1");
        assert!(last.schema.is_none());
    }
}
