//! Repository application reads. Engine requests keep their own SigV4 boundary.

use std::sync::Arc;

use axum::{
    Extension, Json, Router,
    extract::{Path, Query, State},
    response::{IntoResponse, Response},
    routing::get,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{
    Catalog, CatalogError,
    metadata::TableMetadata,
    names::{Namespace, TableName},
};
use crate::{app, auth::Principal, server::Server};

const SNAPSHOT_LIMIT: usize = 50;
const MAX_SCHEMA_BYTES: usize = 512 * 1024;

pub(crate) fn routes() -> Router<Arc<Server>> {
    Router::new().route("/api/repos/{owner}/{name}/tables", get(browse))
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
        .map(|name| Namespace::new(name.split('.').map(str::to_owned).collect()))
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
