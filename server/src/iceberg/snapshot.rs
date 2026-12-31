//! One retained Git view for all the table reads in a request.
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use bytes::Bytes;
use crab_coordination::read_retention_runtime::{ReadRetentionPin, RetainedRead};
use crab_metadata::capsule_protocol::MAX_CATALOG_BYTES;
use crab_remote_git::{OperationKind, RepositoryOptions, Revision};
use serde_json::Value;
use tokio::sync::{OnceCell, OwnedSemaphorePermit, Semaphore};
use uuid::Uuid;

use super::dependencies::scan;
use super::query::timing::Phase;
use super::{
    Catalog, CatalogError, Failure, Reader, TableMetadata, TableName, dependencies,
    preview::unsupported, tree,
};
use crate::{
    api::artifact_content::Capture,
    cells::repository::iceberg_query::{ReaderClaim, Restart},
};
use crab_server_sql_protocol::ScanPlan;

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

#[derive(Default)]
struct Claim {
    retained: OnceCell<RetainedRead>,
    warm: AtomicBool,
}

type ViewKey = (Uuid, u32, crab_remote_git::RepositoryIdentity, String);

// Every reader still resolves its own ref at origin and authorizes its
// own caller. Idle SQL claims own no reader, data, credentials or pins.
pub(super) struct Claims {
    slots: Mutex<HashMap<ViewKey, Weak<Claim>>>,
    idle: Arc<Semaphore>,
}

impl Default for Claims {
    fn default() -> Self {
        Self {
            slots: Mutex::default(),
            idle: Arc::new(Semaphore::new(8)),
        }
    }
}

impl Claims {
    fn slot(&self, key: ViewKey) -> Result<Arc<Claim>, CatalogError> {
        let mut slots = self.slots.lock().map_err(|_| lost())?;
        slots.retain(|_, slot| slot.strong_count() != 0);
        if let Some(slot) = slots.get(&key).and_then(Weak::upgrade)
            && slot.retained.get().is_none_or(|owner| owner.pin().is_ok())
        {
            return Ok(slot);
        }
        let slot = Arc::new(Claim::default());
        slots.insert(key, Arc::downgrade(&slot));
        Ok(slot)
    }
}

pub(super) struct Pinned<'a> {
    catalog: &'a Catalog,
    reader: Reader,
    pin: Arc<ReadRetentionPin>,
    owner: Arc<Claim>,
}

pub(super) struct Bound {
    index: super::manifest_cache::Index,
    metadata: TableMetadata,
    requested: Option<i64>,
    schema: Value,
}

impl Bound {
    pub(super) fn identity(&self) -> Result<(Uuid, i32, Option<i64>), CatalogError> {
        let (snapshot, schema) = self.metadata.select_snapshot(self.requested)?;
        Ok((
            self.metadata.table_uuid,
            schema,
            snapshot.map(|s| s.snapshot_id),
        ))
    }

    pub(super) fn projected_columns(&self, plan: &ScanPlan) -> Vec<&str> {
        // Planner hints also include expression aliases needed for rebinding.
        // Only names in the pinned schema are physical input columns.
        self.schema["fields"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|field| field["name"].as_str())
            .filter(|name| plan.columns.contains(*name))
            .collect()
    }

    fn frame(&self) -> Result<Vec<u8>, CatalogError> {
        let schema = self.schema_bytes()?;
        let mut frame = (schema.len() as u32).to_le_bytes().to_vec();
        frame.extend_from_slice(&schema);
        Ok(frame)
    }

    pub(super) fn schema_bytes(&self) -> Result<Vec<u8>, CatalogError> {
        let error = || unsupported("The Iceberg schema is unavailable for table queries");
        let schema = serde_json::to_vec(&self.schema).map_err(|_| error())?;
        if schema.len() > MAX_SCHEMA_BYTES {
            return Err(error());
        }
        Ok(schema)
    }
}

pub(super) struct Rows {
    pub table: Uuid,
    pub payload: Vec<u8>,
}

pub(super) struct InputScan {
    pub table: Uuid,
    pub snapshot: Option<i64>,
    pub schema: i32,
    pub scan: scan::Scan,
}

fn lost() -> CatalogError {
    CatalogError::Unavailable("Table read retention expired".into())
}

impl<'a> Pinned<'a> {
    pub(super) async fn open(catalog: &'a Catalog) -> Result<Self, CatalogError> {
        Self::at(catalog, &catalog.reference, false).await
    }

    pub(super) async fn at(
        catalog: &'a Catalog,
        reference: &str,
        background: bool,
    ) -> Result<Self, CatalogError> {
        Self::acquire(catalog, reference, background, None).await
    }

    pub(super) async fn acquire(
        catalog: &'a Catalog,
        reference: &str,
        background: bool,
        restart: Option<&mut Restart>,
    ) -> Result<Self, CatalogError> {
        let mut options = catalog.server.options;
        if background {
            // Git validates wall time again at finish, after the last group.
            // Preserve all other limits and leave unrelated readers unchanged.
            let mut limits = options.operation_limits();
            limits.max_duration = Duration::from_secs(crab_server_sql_protocol::BACKGROUND_SECONDS);
            options = RepositoryOptions::new(options.object_limits(), limits)
                .map_err(super::read_failure)?;
        }
        let result = catalog
            .server
            .iceberg
            .pressure
            .observe(Self::capture(catalog, reference, options, restart))
            .await;
        Phase::View.end();
        result
    }

    async fn capture(
        catalog: &'a Catalog,
        reference: &str,
        options: RepositoryOptions,
        restart: Option<&mut Restart>,
    ) -> Result<Self, CatalogError> {
        let repo = &catalog.repository;
        let server = &catalog.server;
        let revision = Revision::parse(reference).map_err(super::read_failure)?;
        let options = options.without_ref_namespace(crate::git::ACTIONS_EVENTS);
        let cancel = server.cancellation.child_token();
        // Both the claim and Git reader must derive from this exact view.
        // Reopening the branch after creating a claim could select a newer root.
        let capture = Capture::observe(server, &repo.layout)
            .await
            .map_err(|e| super::api_failure(e.into()))?;
        let (view, git) = repo
            .open_capsule_repository(server, options, &cancel)
            .await
            .map_err(super::service_failure)?;
        Phase::View.end();
        let owner = server.iceberg.retained.slot((
            repo.id,
            repo.ownership_epoch,
            repo.identity.clone(),
            view.state_digest(),
        ))?;
        if let Some(scope) = restart {
            let lookup = view
                .pointer_catalog_lookup(&repo.layout, MAX_CATALOG_BYTES)
                .map_err(|e| super::api_failure(e.into()))?;
            let (key, claim) = capture
                .checkpoint(&repo.layout, &view, &lookup)
                .await
                .map_err(|e| super::api_failure(e.into()))?;
            scope.reader = Some(ReaderClaim {
                owner: key,
                revision: claim.revision().map_err(|_| lost())?,
            });
        }
        let retained = owner
            .retained
            .get_or_try_init(|| async {
                let lookup = view.pointer_catalog_lookup(&repo.layout, MAX_CATALOG_BYTES)?;
                capture.retain(&repo.layout, &view, &lookup).await
            })
            .await
            .map_err(|e| super::api_failure(e.into()))?;
        let pin = retained.pin().map_err(|_| lost())?;
        Phase::Retain.end();
        let reader = Reader::open(git, OperationKind::Content, &revision, repo.id, cancel).await?;
        Ok(Self {
            catalog,
            reader,
            pin,
            owner,
        })
    }

    pub(super) fn shared(&self) -> bool {
        // A warm claim lets the first reader bypass the retention write
        // before siblings finish opening Git. Only wait if another SQL
        // slot is occupied. The Cell still decides admission per attempt.
        let server = &self.catalog.server;
        Arc::strong_count(&self.owner) > 1
            && server.iceberg.queries.available_permits() + 1 < server.cell_capacity.iceberg_slots()
    }

    pub(super) fn keep_warm(&self) {
        let server = &self.catalog.server;
        let Ok(permit) = server.iceberg.retained.idle.clone().try_acquire_owned() else {
            return;
        };
        if self.owner.warm.swap(true, Ordering::Relaxed) {
            return;
        }
        // Bridge short gaps between SQL waves. Never extend an existing
        // timer or wait for idle capacity. Active pins survive timer expiry.
        let owner = self.owner.clone();
        let stop = server.cancellation.clone();
        let expires = tokio::time::Instant::now() + Duration::from_secs(3);
        server.receives.spawn(async move {
            tokio::select! {
                () = stop.cancelled() => {},
                () = tokio::time::sleep_until(expires) => {},
            }
            owner.warm.store(false, Ordering::Relaxed);
            drop((owner, permit));
        });
    }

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
        let repo = &self.catalog.repository;
        let index =
            super::manifest_cache::Index::open(self.catalog.server.iceberg.cache.as_deref()).await;
        let metadata = super::read_metadata(repo.id, &repo.layout, &pointer, &index).await?;
        let (_, id) = metadata.select_snapshot(requested)?;
        let schema = projection(&metadata, id)?;
        Ok(Bound {
            index,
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
        tokio::select! {
            biased;
            _ = self.pin.cancellation().cancelled() => Err(lost().into()),
            result = self.preview(bound) => result,
        }
    }

    pub(super) async fn expired(&self) -> CatalogError {
        self.pin.cancellation().cancelled().await;
        lost()
    }

    pub(super) async fn estimate(
        &self,
        bound: &Bound,
        plan: &ScanPlan,
    ) -> Result<scan::Estimate, CatalogError> {
        let repo = &self.catalog.repository;
        let (snapshot, _) = bound.metadata.select_snapshot(bound.requested)?;
        let Some(snapshot) = snapshot else {
            return Ok(scan::Estimate::default());
        };
        scan::estimate(
            repo.id,
            &repo.layout,
            &bound.metadata,
            snapshot,
            &bound.schema,
            plan,
            &bound.index,
        )
        .await
    }

    pub(super) async fn scan(
        &self,
        mut bound: Bound,
        plan: &ScanPlan,
        assignment: Option<(scan::Page, usize)>,
    ) -> Result<InputScan, CatalogError> {
        let repository = &self.catalog.repository;
        let metadata = &bound.metadata;
        let (snapshot, schema) = metadata.select_snapshot(bound.requested)?;
        let fields = bound.schema["fields"]
            .as_array_mut()
            .ok_or_else(|| unsupported("Missing projection fields"))?;
        fields.retain(|field| {
            field["name"]
                .as_str()
                .is_some_and(|name| plan.columns.contains(name))
        });
        let scan = match (snapshot, assignment) {
            (Some(_), Some((page, count))) => {
                scan::Scan::from_page(
                    repository.id,
                    &repository.layout,
                    metadata.table_uuid,
                    &bound.schema,
                    plan,
                    page,
                    count,
                )
                .await?
            }
            (Some(snapshot), None) => {
                scan::plan_scan(
                    repository.id,
                    &repository.layout,
                    metadata,
                    snapshot,
                    &bound.schema,
                    plan,
                    &bound.index,
                )
                .await?
            }
            (None, _) => scan::Scan::default(),
        };
        Ok(InputScan {
            table: metadata.table_uuid,
            schema,
            snapshot: snapshot.map(|s| s.snapshot_id),
            scan,
        })
    }

    async fn preview(&self, bound: Bound) -> Result<Rows, Failure> {
        let repository = &self.catalog.repository;
        let mut payload = bound.frame()?;
        let metadata = &bound.metadata;
        let (snapshot, _) = metadata.select_snapshot(bound.requested)?;
        if let Some(snapshot) = snapshot {
            let root = tree::table_location(repository.id, metadata.table_uuid);
            let files = dependencies::preview_files(
                repository.id,
                &repository.layout,
                &root,
                metadata,
                snapshot,
            )
            .await?;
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
