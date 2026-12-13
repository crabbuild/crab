//! One retained Git view for all the table reads in a request.
use std::sync::Arc;

use bytes::Bytes;
use crab_coordination::read_retention_runtime::{ReadRetentionPin, RetainedRead};
use crab_metadata::capsule_protocol::MAX_CATALOG_BYTES;
use crab_remote_git::{OperationKind, Revision};
use serde_json::Value;
use tokio::sync::OwnedSemaphorePermit;
use uuid::Uuid;

use super::{
    Catalog, CatalogError, Failure, Reader, TableMetadata, TableName, dependencies,
    preview::unsupported, tree,
};
#[cfg(feature = "iceberg-query")]
use super::{dependencies::scan, scan_plan::ScanPlan};
use crate::api::artifact_content::Capture;

const MAX_SCHEMA_BYTES: usize = 512 * 1024;

struct Payload {
    bytes: Vec<u8>,
    _permit: OwnedSemaphorePermit,
}

impl AsRef<[u8]> for Payload {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

// Slow consumers keep their slot until the last body buffer is dropped.
pub(super) fn body(bytes: Vec<u8>, permit: OwnedSemaphorePermit) -> Bytes {
    Bytes::from_owner(Payload {
        bytes,
        _permit: permit,
    })
}

pub(super) struct Pinned<'a> {
    catalog: &'a Catalog,
    reader: Reader,
    pin: Arc<ReadRetentionPin>,
    _owner: RetainedRead,
}

pub(super) enum Scan {
    Preview,
    #[cfg(feature = "iceberg-query")]
    Query(ScanPlan),
}

pub(super) struct Bound {
    metadata: TableMetadata,
    requested: Option<i64>,
    schema: Value,
}

impl Bound {
    pub(super) fn frame(&self) -> Result<Vec<u8>, CatalogError> {
        let error = || unsupported("The Iceberg schema is unavailable for table queries");
        let schema = serde_json::to_vec(&self.schema).map_err(|_| error())?;
        if schema.len() > MAX_SCHEMA_BYTES {
            return Err(error());
        }
        let mut frame = (schema.len() as u32).to_le_bytes().to_vec();
        frame.extend_from_slice(&schema);
        Ok(frame)
    }
}

pub(super) struct Rows {
    #[cfg(feature = "iceberg-query")]
    pub metrics: scan::Metrics,
    pub table: Uuid,
    #[cfg(feature = "iceberg-query")]
    pub snapshot: Option<i64>,
    #[cfg(feature = "iceberg-query")]
    pub schema: i32,
    pub payload: Vec<u8>,
}

fn lost() -> CatalogError {
    CatalogError::Unavailable("Table read retention expired".into())
}

impl<'a> Pinned<'a> {
    pub(super) async fn open(catalog: &'a Catalog) -> Result<Self, CatalogError> {
        let repo = &catalog.repository;
        let server = &catalog.server;
        let revision = Revision::parse(&catalog.reference).map_err(super::read_failure)?;
        let cancel = server.cancellation.child_token();
        // Both the claim and Git reader must derive from this exact view.
        // Reopening the branch after creating a claim could select a newer root.
        let capture = Capture::observe(server, &repo.layout)
            .await
            .map_err(|e| super::api_failure(e.into()))?;
        let (view, git) = repo
            .open_capsule_repository(server, server.options, &cancel)
            .await
            .map_err(super::service_failure)?;
        let lookup = view
            .pointer_catalog_lookup(&repo.layout, MAX_CATALOG_BYTES)
            .map_err(|e| super::api_failure(e.into()))?;
        let owner = capture
            .retain(&repo.layout, &view, &lookup)
            .await
            .map_err(|e| super::api_failure(e.into()))?;
        let pin = owner.pin().map_err(|_| lost())?;
        let reader = Reader::open(git, OperationKind::Content, &revision, repo.id, cancel).await?;
        Ok(Self {
            catalog,
            reader,
            pin,
            _owner: owner,
        })
    }

    #[cfg(feature = "iceberg-query")]
    pub(super) fn commit(&self) -> String {
        self.reader.snapshot.commit_oid().to_string()
    }

    pub(super) async fn finish<T>(self, result: Result<T, Failure>) -> Result<T, CatalogError> {
        let output = self.reader.finish(result).await?;
        self.pin.ensure_valid().map_err(|_| lost())?;
        Ok(output)
    }

    pub(super) async fn bind(
        &self,
        table: &TableName,
        requested: Option<i64>,
    ) -> Result<Bound, Failure> {
        let pointer = self.reader.table(table).await?;
        let metadata = self.catalog.metadata(&pointer).await?;
        let (_, id) = metadata.select_snapshot(requested)?;
        let schema = projection(&metadata, id)?;
        Ok(Bound {
            metadata,
            requested,
            schema,
        })
    }

    pub(super) async fn rows(
        &self,
        table: &TableName,
        requested: Option<i64>,
    ) -> Result<Rows, Failure> {
        let bound = self.bind(table, requested).await?;
        self.capture(bound, &Scan::Preview).await
    }

    pub(super) async fn capture(&self, bound: Bound, scan: &Scan) -> Result<Rows, Failure> {
        tokio::select! {
            biased;
            _ = self.pin.cancellation().cancelled() => Err(lost().into()),
            result = self.load(bound,scan) => result,
        }
    }

    async fn load(&self, bound: Bound, scan: &Scan) -> Result<Rows, Failure> {
        let repository = &self.catalog.repository;
        #[cfg(feature = "iceberg-query")]
        let mut bound = bound;
        #[cfg(feature = "iceberg-query")]
        if let Scan::Query(plan) = scan
            && let Some(columns) = &plan.columns
        {
            let fields = bound.schema["fields"]
                .as_array_mut()
                .ok_or_else(|| unsupported("Missing projection fields"))?;
            fields.retain(|field| {
                field["name"]
                    .as_str()
                    .is_some_and(|name| columns.contains(name))
            });
        }
        let mut payload = bound.frame()?;
        let metadata = &bound.metadata;
        let (snapshot, _schema_id) = metadata.select_snapshot(bound.requested)?;
        #[cfg(feature = "iceberg-query")]
        let mut metrics = scan::Metrics::default();
        if let Some(snapshot) = snapshot {
            let files = match scan {
                Scan::Preview => {
                    let root = tree::table_location(repository.id, metadata.table_uuid);
                    dependencies::preview_files(
                        repository.id,
                        &repository.layout,
                        &root,
                        metadata,
                        snapshot,
                    )
                    .await?
                }
                #[cfg(feature = "iceberg-query")]
                Scan::Query(plan) => {
                    scan::files(
                        repository.id,
                        &repository.layout,
                        metadata,
                        snapshot,
                        &bound.schema,
                        plan,
                        &mut metrics,
                    )
                    .await?
                }
            };
            for file in files {
                payload.extend_from_slice(&(file.bytes.len() as u32).to_le_bytes());
                payload.extend_from_slice(&(file.deleted.len() as u32).to_le_bytes());
                for position in file.deleted {
                    let position = u32::try_from(position)
                        .map_err(|_| unsupported("Invalid Iceberg delete position"))?;
                    payload.extend_from_slice(&position.to_le_bytes());
                }
                payload.extend_from_slice(&file.bytes);
            }
        }
        Ok(Rows {
            table: metadata.table_uuid,
            #[cfg(feature = "iceberg-query")]
            metrics,
            #[cfg(feature = "iceberg-query")]
            snapshot: snapshot.map(|s| s.snapshot_id),
            #[cfg(feature = "iceberg-query")]
            schema: _schema_id,
            payload,
        })
    }
}

fn projection(metadata: &TableMetadata, schema_id: i32) -> Result<Value, CatalogError> {
    let error = || unsupported("The Iceberg schema is unavailable for table queries");
    let mut schema = metadata
        .schemas
        .iter()
        .find(|schema| schema["schema-id"].as_i64() == Some(i64::from(schema_id)))
        .cloned()
        .ok_or_else(error)?;
    let fields = schema["fields"].as_array_mut().ok_or_else(error)?;
    for field in fields {
        let field = field.as_object_mut().ok_or_else(error)?;
        // A JSON number would lose precision during browser decoding. Cast
        // the original numeric lexeme in the SQL engine instead.
        if let Some(default @ Value::Number(_)) = field.get_mut("initial-default") {
            *default = Value::String(default.to_string());
        }
    }
    let identity_ids: std::collections::BTreeSet<i64> = metadata
        .partition_specs
        .iter()
        .filter_map(|spec| spec["fields"].as_array())
        .flatten()
        .filter(|field| field["transform"].as_str() == Some("identity"))
        .filter_map(|field| field["source-id"].as_i64())
        .collect();
    schema["identity-ids"] = serde_json::json!(identity_ids);
    Ok(schema)
}
