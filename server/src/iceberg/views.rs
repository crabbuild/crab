//! Git-versioned Iceberg SQL views. The server stores representations without executing them.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use axum::{
    Extension, Json,
    body::Bytes,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use crab_storage::{StorageError, Store, StoreLayout};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use super::{
    Catalog, CatalogError, Failure, MAX_METADATA_BYTES, Namespace, Reader, TableName,
    commit::{self, Edit, Outcome},
    handlers::{Identifier, Parameters, parse},
    pagination::{self, List},
    replay::Key,
    storage_failure, tree, write_metadata_bytes,
};
use crate::{auth::Principal, server::Server};

pub(super) const ENDPOINTS: [&str; 8] = [
    "GET /v1/{prefix}/namespaces/{namespace}/views",
    "POST /v1/{prefix}/namespaces/{namespace}/views",
    "GET /v1/{prefix}/namespaces/{namespace}/views/{view}",
    "HEAD /v1/{prefix}/namespaces/{namespace}/views/{view}",
    "POST /v1/{prefix}/namespaces/{namespace}/views/{view}",
    "DELETE /v1/{prefix}/namespaces/{namespace}/views/{view}",
    "POST /v1/{prefix}/namespaces/{namespace}/register-view",
    "POST /v1/{prefix}/views/rename",
];
const HISTORY_SIZE: &str = "version.history.num-entries";
const DEFAULT_HISTORY_SIZE: usize = 10;

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub(super) struct Pointer {
    view_uuid: Uuid,
    metadata_location: String,
}

impl Pointer {
    fn from_location(repository: Uuid, location: String) -> Result<Self, CatalogError> {
        let pointer = tree::Pointer::from_location(repository, &location).ok_or_else(|| {
            invalid("Use a canonical metadata file in this repository's table bucket")
        })?;
        Ok(Self {
            view_uuid: pointer.table_uuid,
            metadata_location: location,
        })
    }

    pub(super) fn parse(repository: Uuid, bytes: &[u8]) -> Result<Self, CatalogError> {
        let pointer: Self =
            serde_json::from_slice(bytes).map_err(|_| invalid("Invalid Iceberg view pointer"))?;
        let canonical = Self::from_location(repository, pointer.metadata_location)?;
        if canonical.view_uuid != pointer.view_uuid {
            return Err(invalid(
                "The Iceberg view pointer names another view's metadata",
            ));
        }
        Ok(canonical)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(super) struct Metadata {
    view_uuid: Uuid,
    format_version: u8,
    location: String,
    schemas: Vec<Value>,
    current_version_id: i32,
    versions: Vec<Version>,
    version_log: Vec<History>,
    #[serde(default)]
    properties: BTreeMap<String, String>,
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
struct Version {
    version_id: i32,
    timestamp_ms: i64,
    schema_id: i32,
    summary: BTreeMap<String, String>,
    representations: Vec<Representation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    default_catalog: Option<String>,
    default_namespace: Vec<String>,
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Representation {
    Sql { sql: String, dialect: String },
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
struct History {
    version_id: i32,
    timestamp_ms: i64,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(super) struct Loaded {
    metadata_location: String,
    metadata: Metadata,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(super) struct Create {
    name: String,
    location: Option<String>,
    schema: Value,
    view_version: Version,
    #[serde(default)]
    properties: BTreeMap<String, String>,
}

#[derive(Deserialize)]
pub(super) struct UpdateRequest {
    identifier: Option<Identifier>,
    #[serde(default)]
    requirements: Vec<Requirement>,
    updates: Vec<Update>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
enum Requirement {
    AssertViewUuid { uuid: Uuid },
}

#[derive(Deserialize)]
#[serde(
    tag = "action",
    rename_all = "kebab-case",
    rename_all_fields = "kebab-case"
)]
enum Update {
    AssignUuid { uuid: Uuid },
    UpgradeFormatVersion { format_version: u8 },
    SetLocation { location: String },
    AddSchema { schema: Value },
    AddViewVersion { view_version: Version },
    SetCurrentViewVersion { view_version_id: i32 },
    SetProperties { updates: BTreeMap<String, String> },
    RemoveProperties { removals: Vec<String> },
}

pub(super) enum Change {
    Create(TableName, Create),
    Update(TableName, UpdateRequest),
    Drop(TableName),
    Rename(TableName, TableName),
    Register(TableName, Pointer),
}

fn invalid(reason: &str) -> CatalogError {
    CatalogError::BadRequest(reason.to_owned())
}

fn missing(view: &TableName) -> CatalogError {
    CatalogError::NoSuchView(format!("View does not exist: {view}"))
}

fn schema_id(schema: &Value) -> Option<i32> {
    if schema.get("type")?.as_str()? != "struct" {
        return None;
    }
    schema.get("fields")?.as_array()?;
    i32::try_from(schema.get("schema-id")?.as_i64()?)
        .ok()
        .filter(|id| *id >= 0)
}

impl Version {
    fn dialects(&self) -> Result<BTreeSet<String>, CatalogError> {
        let mut dialects = BTreeSet::new();
        for representation in &self.representations {
            let Representation::Sql { sql, dialect } = representation;
            if sql.trim().is_empty()
                || dialect.trim().is_empty()
                || !dialects.insert(dialect.to_lowercase())
            {
                return Err(invalid(
                    "Each view version needs one nonempty query per SQL dialect",
                ));
            }
        }
        if dialects.is_empty() {
            return Err(invalid("A view version needs a SQL representation"));
        }
        Ok(dialects)
    }
}

impl Metadata {
    fn history_size(&self) -> Result<usize, CatalogError> {
        self.properties
            .get(HISTORY_SIZE)
            .map_or(Ok(DEFAULT_HISTORY_SIZE), |size| {
                size.parse::<usize>()
                    .ok()
                    .filter(|size| *size > 0)
                    .ok_or_else(|| invalid("version.history.num-entries must be positive"))
            })
    }

    fn validate(&self, repository: Uuid, view: Uuid) -> Result<(), CatalogError> {
        if self.format_version != 1
            || self.view_uuid != view
            || self.location != tree::table_location(repository, view)
        {
            return Err(invalid(
                "Iceberg view metadata does not match its repository, UUID, or format",
            ));
        }
        self.history_size()?;
        let mut schemas = BTreeSet::new();
        for schema in &self.schemas {
            if !schema_id(schema).is_some_and(|id| schemas.insert(id)) {
                return Err(invalid("Invalid or duplicate Iceberg view schema"));
            }
        }
        let mut versions = BTreeSet::new();
        for version in &self.versions {
            if version.version_id < 1
                || !versions.insert(version.version_id)
                || !schemas.contains(&version.schema_id)
            {
                return Err(invalid("Invalid Iceberg view version or schema ID"));
            }
            version.dialects()?;
        }
        if !versions.contains(&self.current_version_id)
            || self
                .version_log
                .iter()
                .any(|entry| !versions.contains(&entry.version_id))
        {
            return Err(invalid(
                "Iceberg view metadata references an unknown version",
            ));
        }
        Ok(())
    }

    fn version(&self, id: i32) -> Result<&Version, CatalogError> {
        self.versions
            .iter()
            .find(|version| version.version_id == id)
            .ok_or_else(|| invalid("Unknown Iceberg view version"))
    }

    fn apply(&mut self, request: &UpdateRequest, now: i64) -> Result<(), CatalogError> {
        if request
            .requirements
            .iter()
            .any(|Requirement::AssertViewUuid { uuid }| *uuid != self.view_uuid)
        {
            return Err(CatalogError::CommitFailed(
                "Requirement failed: the view UUID changed".into(),
            ));
        }
        let dialects = self.version(self.current_version_id)?.dialects()?;
        let previous_max = self
            .versions
            .iter()
            .map(|version| version.version_id)
            .max()
            .unwrap_or(0);
        let mut last_schema = None;
        let mut last_version = None;
        let mut history = None;
        for update in &request.updates {
            match update {
                Update::AssignUuid { uuid } if *uuid == self.view_uuid => {}
                Update::UpgradeFormatVersion { format_version: 1 } => {}
                Update::SetLocation { location }
                    if location.trim_end_matches('/') == self.location => {}
                Update::AddSchema { schema } => {
                    let mut schema = schema
                        .as_object()
                        .cloned()
                        .ok_or_else(|| invalid("Invalid view schema"))?;
                    schema.remove("schema-id");
                    let identical = self
                        .schemas
                        .iter()
                        .find(|old| {
                            old.as_object().is_some_and(|old| {
                                old.iter()
                                    .filter(|(key, _)| *key != "schema-id")
                                    .eq(schema.iter())
                            })
                        })
                        .and_then(schema_id);
                    let id = if let Some(id) = identical {
                        id
                    } else {
                        let id = next(self.schemas.iter().filter_map(schema_id), -1)?;
                        schema.insert("schema-id".to_owned(), id.into());
                        self.schemas.push(Value::Object(schema));
                        id
                    };
                    last_schema = Some(id);
                }
                Update::AddViewVersion { view_version } => {
                    let mut version = view_version.clone();
                    if version.schema_id == -1 {
                        version.schema_id =
                            last_schema.ok_or_else(|| invalid("No view schema was added"))?;
                    }
                    version.version_id =
                        next(self.versions.iter().map(|version| version.version_id), 0)?;
                    last_version = Some((version.version_id, version.timestamp_ms));
                    self.versions.push(version);
                }
                Update::SetCurrentViewVersion { view_version_id } => {
                    let (id, timestamp_ms) = if *view_version_id == -1 {
                        last_version.ok_or_else(|| invalid("No view version was added"))?
                    } else {
                        (*view_version_id, now)
                    };
                    self.version(id)?;
                    if id != self.current_version_id {
                        self.current_version_id = id;
                        history = Some(History {
                            version_id: id,
                            timestamp_ms,
                        });
                    }
                }
                Update::SetProperties { updates } => self.properties.extend(updates.clone()),
                Update::RemoveProperties { removals } => {
                    self.properties.retain(|key, _| !removals.contains(key))
                }
                _ => return Err(invalid("View format, UUID, and managed location are fixed")),
            }
        }
        let current = self.version(self.current_version_id)?.dialects()?;
        if self
            .properties
            .get("replace.drop-dialect.allowed")
            .is_none_or(|value| value != "true")
            && !dialects.is_subset(&current)
        {
            return Err(invalid(
                "The replacement would remove an existing SQL dialect",
            ));
        }
        self.version_log.extend(history);
        // Keep the active version and any versions introduced by this commit.
        let mut keep: BTreeSet<_> = self
            .versions
            .iter()
            .filter_map(|version| {
                (version.version_id > previous_max || version.version_id == self.current_version_id)
                    .then_some(version.version_id)
            })
            .collect();
        let mut ids: Vec<_> = self
            .versions
            .iter()
            .map(|version| version.version_id)
            .collect();
        ids.sort_unstable_by(|a, b| b.cmp(a));
        let history_size = self.history_size()?;
        for id in ids {
            if keep.len() >= history_size {
                break;
            }
            keep.insert(id);
        }
        self.versions
            .retain(|version| keep.contains(&version.version_id));
        self.version_log
            .retain(|entry| keep.contains(&entry.version_id));
        Ok(())
    }
}

fn next(ids: impl Iterator<Item = i32>, initial: i32) -> Result<i32, CatalogError> {
    ids.max()
        .unwrap_or(initial)
        .checked_add(1)
        .ok_or_else(|| invalid("Iceberg view ID exhausted"))
}

pub(super) async fn read_metadata(
    repository: Uuid,
    layout: &StoreLayout<Store>,
    pointer: &Pointer,
) -> Result<Metadata, CatalogError> {
    let key = tree::storage_key(repository, &pointer.metadata_location)
        .ok_or_else(|| invalid("Invalid view metadata location"))?;
    let (bytes, _) = layout
        .store()
        .get_with_etag_bounded(&layout.table_path(&key), MAX_METADATA_BYTES)
        .await
        .map_err(|error| match error {
            StorageError::NotFound { .. } => {
                CatalogError::NoSuchView("Iceberg view metadata is missing".into())
            }
            error => storage_failure(error),
        })?;
    let metadata: Metadata = serde_json::from_slice(&bytes).map_err(|error| {
        CatalogError::BadRequest(format!("Invalid Iceberg view metadata: {error}"))
    })?;
    metadata.validate(repository, pointer.view_uuid)?;
    Ok(metadata)
}

impl Reader {
    pub(super) async fn vacant_name(&self, name: &TableName) -> Result<(), Failure> {
        self.namespace(&name.namespace).await?;
        let kind = if self.file(&tree::pointer_path(name)).await?.is_some() {
            "Table"
        } else if self.file(&tree::view_path(name)).await?.is_some() {
            "View"
        } else {
            return Ok(());
        };
        Err(CatalogError::AlreadyExists(format!("{kind} already exists: {name}")).into())
    }

    async fn view(&self, name: &TableName) -> Result<Bytes, Failure> {
        self.file(&tree::view_path(name))
            .await?
            .ok_or_else(|| missing(name).into())
    }
}

impl Catalog {
    pub(super) async fn edit_view(
        &self,
        reader: &Reader,
        change: &Change,
        now: i64,
    ) -> Result<(Edit, Outcome, String), Failure> {
        let mut edit = Edit::default();
        let repository = self.repository.id;
        let (name, previous, metadata, action) = match change {
            Change::Drop(name) => {
                reader.view(name).await?;
                edit.remove(&tree::view_path(name))?;
                return Ok((edit, Outcome::Done, format!("Drop Iceberg view {name}")));
            }
            Change::Rename(source, destination) => {
                let pointer = reader.view(source).await?;
                reader.vacant_name(destination).await?;
                edit.remove(&tree::view_path(source))?;
                edit.put(&tree::view_path(destination), pointer.to_vec())?;
                return Ok((
                    edit,
                    Outcome::Done,
                    format!("Rename Iceberg view {source} to {destination}"),
                ));
            }
            Change::Register(name, pointer) => {
                reader.vacant_name(name).await?;
                let metadata = read_metadata(repository, &self.repository.layout, pointer).await?;
                edit.put(&tree::view_path(name), tree::canonical(pointer)?)?;
                let loaded = Loaded {
                    metadata_location: pointer.metadata_location.clone(),
                    metadata,
                };
                return Ok((
                    edit,
                    Outcome::View(Box::new(loaded)),
                    format!("Register Iceberg view {name}"),
                ));
            }
            Change::Create(name, request) => {
                reader.vacant_name(name).await?;
                let view = Uuid::now_v7();
                let location = tree::table_location(repository, view);
                if request
                    .location
                    .as_deref()
                    .is_some_and(|value| value != location)
                {
                    return Err(invalid("The catalog assigns view locations").into());
                }
                let mut version = request.view_version.clone();
                let mut schema = request.schema.clone();
                let fields = schema
                    .as_object_mut()
                    .ok_or_else(|| invalid("Invalid view schema"))?;
                fields.insert("schema-id".to_owned(), 0.into());
                version.schema_id = 0;
                version.version_id = 1;
                let initial = History {
                    version_id: 1,
                    timestamp_ms: version.timestamp_ms,
                };
                let metadata = Metadata {
                    view_uuid: view,
                    format_version: 1,
                    location,
                    schemas: vec![schema],
                    current_version_id: 1,
                    versions: vec![version],
                    version_log: vec![initial],
                    properties: request.properties.clone(),
                };
                (name, None, metadata, "Create")
            }
            Change::Update(name, request) => {
                let pointer = Pointer::parse(repository, &reader.view(name).await?)?;
                let mut metadata =
                    read_metadata(repository, &self.repository.layout, &pointer).await?;
                metadata.apply(request, now)?;
                (name, Some(pointer.metadata_location), metadata, "Update")
            }
        };
        metadata.validate(repository, metadata.view_uuid)?;
        let location =
            tree::next_metadata_location(repository, metadata.view_uuid, previous.as_deref());
        let bytes = serde_json::to_vec(&metadata)
            .map_err(|_| CatalogError::Internal("Could not encode Iceberg view metadata".into()))?;
        write_metadata_bytes(&self.repository, &location, bytes).await?;
        let pointer = Pointer {
            view_uuid: metadata.view_uuid,
            metadata_location: location.clone(),
        };
        edit.put(&tree::view_path(name), tree::canonical(&pointer)?)?;
        Ok((
            edit,
            Outcome::View(Box::new(Loaded {
                metadata_location: location,
                metadata,
            })),
            format!("{action} Iceberg view {name}"),
        ))
    }
}

type Answer = Result<Response, CatalogError>;

async fn publish(catalog: Catalog, change: Change, key: Option<Extension<Key>>) -> Answer {
    match catalog
        .publish(commit::Change::View(change), key.map(|Extension(key)| key))
        .await?
    {
        Outcome::View(loaded) => Ok(Json(loaded).into_response()),
        Outcome::Done => Ok(StatusCode::NO_CONTENT.into_response()),
        _ => Err(CatalogError::Internal(
            "Unexpected Iceberg view publication outcome".into(),
        )),
    }
}

pub(super) async fn list(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((prefix, namespace)): Path<(String, String)>,
    parameters: Parameters<pagination::Query>,
) -> Answer {
    let Query(query) = parameters?;
    let _permit = server.iceberg.admit()?;
    let namespace = Namespace::from_path(&namespace)?;
    let catalog = Catalog::open(server, &principal, &prefix).await?;
    Ok(Json(catalog.list(List::Views(&namespace), query).await?).into_response())
}

pub(super) async fn create(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    key: Option<Extension<Key>>,
    Path((prefix, namespace)): Path<(String, String)>,
    body: Bytes,
) -> Answer {
    let _permit = server.iceberg.admit()?;
    let request: Create = parse(&body)?;
    let name = TableName::new(Namespace::from_path(&namespace)?, &request.name)?;
    let catalog = Catalog::open(server, &principal, &prefix).await?;
    publish(catalog, Change::Create(name, request), key).await
}

async fn pinned(
    server: Arc<Server>,
    principal: &Principal,
    prefix: &str,
    name: &TableName,
) -> Result<(Catalog, Pointer), CatalogError> {
    let catalog = Catalog::open(server, principal, prefix).await?;
    let reader = catalog.read().await?;
    let result = reader.view(name).await;
    let pointer = Pointer::parse(catalog.repository.id, &reader.finish(result).await?)?;
    Ok((catalog, pointer))
}

pub(super) async fn load(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((prefix, namespace, view)): Path<(String, String, String)>,
) -> Answer {
    let _permit = server.iceberg.admit()?;
    let name = TableName::new(Namespace::from_path(&namespace)?, &view)?;
    let (catalog, pointer) = pinned(server, &principal, &prefix, &name).await?;
    let metadata =
        read_metadata(catalog.repository.id, &catalog.repository.layout, &pointer).await?;
    Ok(Json(Loaded {
        metadata_location: pointer.metadata_location,
        metadata,
    })
    .into_response())
}

pub(super) async fn exists(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((prefix, namespace, view)): Path<(String, String, String)>,
) -> Answer {
    let _permit = server.iceberg.admit()?;
    let name = TableName::new(Namespace::from_path(&namespace)?, &view)?;
    pinned(server, &principal, &prefix, &name).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

pub(super) async fn update(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    key: Option<Extension<Key>>,
    Path((prefix, namespace, view)): Path<(String, String, String)>,
    body: Bytes,
) -> Answer {
    let _permit = server.iceberg.admit()?;
    let request: UpdateRequest = parse(&body)?;
    let name = TableName::new(Namespace::from_path(&namespace)?, &view)?;
    if let Some(identifier) = &request.identifier
        && identifier.table()? != name
    {
        return Err(invalid("The view identifier differs from the request path"));
    }
    let catalog = Catalog::open(server, &principal, &prefix).await?;
    publish(catalog, Change::Update(name, request), key).await
}

pub(super) async fn drop_view(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    key: Option<Extension<Key>>,
    Path((prefix, namespace, view)): Path<(String, String, String)>,
) -> Answer {
    let _permit = server.iceberg.admit()?;
    let name = TableName::new(Namespace::from_path(&namespace)?, &view)?;
    let catalog = Catalog::open(server, &principal, &prefix).await?;
    publish(catalog, Change::Drop(name), key).await
}

#[derive(Deserialize)]
struct Rename {
    source: Identifier,
    destination: Identifier,
}

pub(super) async fn rename(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    key: Option<Extension<Key>>,
    Path(prefix): Path<String>,
    body: Bytes,
) -> Answer {
    let _permit = server.iceberg.admit()?;
    let request: Rename = parse(&body)?;
    let catalog = Catalog::open(server, &principal, &prefix).await?;
    publish(
        catalog,
        Change::Rename(request.source.table()?, request.destination.table()?),
        key,
    )
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct Register {
    name: String,
    metadata_location: String,
}

pub(super) async fn register(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    key: Option<Extension<Key>>,
    Path((prefix, namespace)): Path<(String, String)>,
    body: Bytes,
) -> Answer {
    let _permit = server.iceberg.admit()?;
    let request: Register = parse(&body)?;
    let name = TableName::new(Namespace::from_path(&namespace)?, &request.name)?;
    let catalog = Catalog::open(server, &principal, &prefix).await?;
    let pointer = Pointer::from_location(catalog.repository.id, request.metadata_location)?;
    publish(catalog, Change::Register(name, pointer), key).await
}
