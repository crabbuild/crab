//! Iceberg table metadata: creation, requirement checks, and updates.
//!
//! The catalog applies the REST specification's table requirements and
//! updates to format version 2 and 3 metadata, following Iceberg Java's metadata
//! builder. Creation runs the same updates from empty metadata, so a staged
//! create that an engine commits later lands exactly as a direct create.
//! Schemas, partition specs, sort orders, and statistics stay JSON values:
//! the catalog validates field identity, evolution and default values.

mod builder;
pub(super) mod evolution;
mod schema;

use std::collections::BTreeMap;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use uuid::Uuid;

use super::{error::CatalogError, tree};
pub(super) use builder::Builder;

const FORMAT_VERSION: u8 = 2;
const ROW_LINEAGE_VERSION: u8 = 3;
/// Tells engines not to delete files. Other refs, tags, and history may
/// still read a file that one branch's metadata drops.
const GC_ENABLED: &str = "gc.enabled";
const MAIN: &str = "main";
const FORMAT_VERSION_PROPERTY: &str = "format-version";
/// Partition field IDs start here in format version 2.
const PARTITION_DATA_ID_START: i32 = 1000;
const PREVIOUS_VERSIONS_MAX: &str = "write.metadata.previous-versions-max";
const DEFAULT_PREVIOUS_VERSIONS: usize = 100;
/// These move a table's files out of its location, where table storage and
/// cleanup cannot see them.
const RELOCATING_PROPERTIES: [&str; 5] = [
    "write.data.path",
    "write.metadata.path",
    "write.folder-storage.path",
    "write.object-storage.path",
    "write.location-provider.impl",
];

fn invalid(message: impl Into<String>) -> CatalogError {
    CatalogError::BadRequest(message.into())
}

fn requirement_failed(message: impl std::fmt::Display) -> CatalogError {
    CatalogError::CommitFailed(format!("Requirement failed: {message}"))
}

/// Managed table metadata.
#[derive(PartialEq, Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(super) struct TableMetadata {
    pub(super) format_version: u8,
    pub(super) table_uuid: Uuid,
    pub(super) location: String,
    pub(super) last_sequence_number: i64,
    pub(super) last_updated_ms: i64,
    pub(super) last_column_id: i32,
    pub(super) current_schema_id: i32,
    pub(super) schemas: Vec<Value>,
    pub(super) default_spec_id: i32,
    pub(super) partition_specs: Vec<Value>,
    pub(super) last_partition_id: i32,
    pub(super) default_sort_order_id: i32,
    pub(super) sort_orders: Vec<Value>,
    #[serde(default)]
    pub(super) properties: BTreeMap<String, String>,
    #[serde(default, with = "current_snapshot")]
    pub(super) current_snapshot_id: Option<i64>,
    #[serde(default, deserialize_with = "snapshot_refs")]
    pub(super) refs: BTreeMap<String, SnapshotRef>,
    #[serde(default)]
    pub(super) snapshots: Vec<Snapshot>,
    #[serde(default)]
    pub(super) statistics: Vec<Value>,
    #[serde(default)]
    pub(super) partition_statistics: Vec<Value>,
    #[serde(default)]
    pub(super) snapshot_log: Vec<SnapshotLogEntry>,
    #[serde(default)]
    pub(super) metadata_log: Vec<MetadataLogEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) next_row_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    encryption_keys: Vec<EncryptedKey>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

fn snapshot_refs<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<String, SnapshotRef>, D::Error> {
    Ok(Option::deserialize(deserializer)?.unwrap_or_default())
}

impl TableMetadata {
    pub(super) fn select_snapshot(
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

/// Format version 2 writes `-1` for "no current snapshot", which every
/// reader accepts; `null` reads the same.
mod current_snapshot {
    use serde::{Deserialize, Deserializer, Serializer};

    pub(super) fn serialize<S: Serializer>(
        id: &Option<i64>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.serialize_i64(id.unwrap_or(-1))
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<i64>, D::Error> {
        Ok(Option::<i64>::deserialize(deserializer)?.filter(|id| *id != -1))
    }
}

#[derive(PartialEq, Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(super) struct Snapshot {
    pub(super) snapshot_id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) parent_snapshot_id: Option<i64>,
    #[serde(default)]
    pub(super) sequence_number: i64,
    pub(super) timestamp_ms: i64,
    pub(super) manifest_list: String,
    pub(super) summary: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) schema_id: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) first_row_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) added_rows: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    key_id: Option<String>,
    /// Fields this catalog does not interpret, kept as the engine wrote them.
    #[serde(flatten)]
    extra: Map<String, Value>,
}

impl Snapshot {
    pub(super) fn operation(&self) -> &str {
        self.summary
            .get("operation")
            .map_or("unknown", String::as_str)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(super) struct SnapshotRef {
    pub(super) snapshot_id: i64,
    #[serde(rename = "type")]
    pub(super) kind: RefKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) min_snapshots_to_keep: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) max_snapshot_age_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) max_ref_age_ms: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum RefKind {
    Branch,
    Tag,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(super) struct SnapshotLogEntry {
    pub(super) timestamp_ms: i64,
    pub(super) snapshot_id: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(super) struct MetadataLogEntry {
    pub(super) timestamp_ms: i64,
    pub(super) metadata_file: String,
}

#[derive(PartialEq, Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(in crate::iceberg) struct EncryptedKey {
    key_id: String,
    encrypted_key_metadata: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    encrypted_by_id: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    properties: BTreeMap<String, String>,
}

impl EncryptedKey {
    fn validate(&self) -> Result<(), CatalogError> {
        if self.key_id.is_empty()
            || self.encrypted_key_metadata.is_empty()
            || STANDARD.decode(&self.encrypted_key_metadata).is_err()
        {
            return Err(invalid(
                "An Iceberg encryption key needs an ID and base64-encoded wrapped metadata",
            ));
        }
        Ok(())
    }
}

/// A `CreateTableRequest`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(super) struct CreateTable {
    pub(super) name: String,
    #[serde(default)]
    pub(super) location: Option<String>,
    pub(super) schema: Value,
    #[serde(default)]
    pub(super) partition_spec: Option<Value>,
    #[serde(default)]
    pub(super) write_order: Option<Value>,
    #[serde(default)]
    pub(super) stage_create: bool,
    #[serde(default)]
    pub(super) properties: BTreeMap<String, String>,
}

/// A `TableRequirement`, checked against the table's current metadata.
#[derive(Clone, Debug, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "kebab-case",
    rename_all_fields = "kebab-case"
)]
#[expect(
    clippy::enum_variant_names,
    reason = "variant names derive the REST specification's assert-* type names"
)]
pub(super) enum Requirement {
    AssertCreate,
    AssertTableUuid {
        uuid: Uuid,
    },
    AssertRefSnapshotId {
        #[serde(rename = "ref")]
        reference: String,
        #[serde(default)]
        snapshot_id: Option<i64>,
    },
    AssertLastAssignedFieldId {
        last_assigned_field_id: i32,
    },
    AssertCurrentSchemaId {
        current_schema_id: i32,
    },
    AssertLastAssignedPartitionId {
        last_assigned_partition_id: i32,
    },
    AssertDefaultSpecId {
        default_spec_id: i32,
    },
    AssertDefaultSortOrderId {
        default_sort_order_id: i32,
    },
}

/// A `TableUpdate`.
#[derive(Clone, Debug, Deserialize)]
#[serde(
    tag = "action",
    rename_all = "kebab-case",
    rename_all_fields = "kebab-case"
)]
pub(super) enum Update {
    AssignUuid {
        uuid: Uuid,
    },
    UpgradeFormatVersion {
        format_version: u8,
    },
    AddSchema {
        schema: Value,
        #[serde(default)]
        last_column_id: Option<i32>,
    },
    SetCurrentSchema {
        schema_id: i32,
    },
    AddSpec {
        spec: Value,
    },
    SetDefaultSpec {
        spec_id: i32,
    },
    AddSortOrder {
        sort_order: Value,
    },
    SetDefaultSortOrder {
        sort_order_id: i32,
    },
    AddSnapshot {
        snapshot: Snapshot,
    },
    SetSnapshotRef {
        ref_name: String,
        #[serde(rename = "type")]
        kind: RefKind,
        snapshot_id: i64,
        #[serde(default)]
        min_snapshots_to_keep: Option<i32>,
        #[serde(default)]
        max_snapshot_age_ms: Option<i64>,
        #[serde(default)]
        max_ref_age_ms: Option<i64>,
    },
    RemoveSnapshots {
        snapshot_ids: Vec<i64>,
    },
    RemoveSnapshotRef {
        ref_name: String,
    },
    SetLocation {
        location: String,
    },
    SetProperties {
        updates: BTreeMap<String, String>,
    },
    RemoveProperties {
        removals: Vec<String>,
    },
    SetStatistics {
        #[serde(default)]
        snapshot_id: Option<i64>,
        statistics: Value,
    },
    RemoveStatistics {
        snapshot_id: i64,
    },
    SetPartitionStatistics {
        partition_statistics: Value,
    },
    RemovePartitionStatistics {
        snapshot_id: i64,
    },
    RemovePartitionSpecs {
        spec_ids: Vec<i32>,
    },
    RemoveSchemas {
        schema_ids: Vec<i32>,
    },
    AddEncryptionKey {
        encryption_key: EncryptedKey,
    },
    RemoveEncryptionKey {
        key_id: String,
    },
    /// Any action this catalog does not know.
    #[serde(other)]
    Unsupported,
}

impl TableMetadata {
    pub(super) fn parse(bytes: &[u8]) -> Result<Self, CatalogError> {
        let mut metadata: Self = serde_json::from_slice(bytes).map_err(|error| {
            CatalogError::Internal(format!("The table metadata file is invalid: {error}"))
        })?;
        if !matches!(
            metadata.format_version,
            FORMAT_VERSION | ROW_LINEAGE_VERSION
        ) {
            return Err(invalid(format!(
                "Table format version {} is not supported",
                metadata.format_version
            )));
        }
        // Iceberg makes main implicit when refs is omitted. Requirement
        // checks and expiration must still see the same head as readers.
        if let Some(snapshot_id) = metadata.current_snapshot_id
            && !metadata.refs.contains_key(MAIN)
        {
            metadata.refs.insert(
                MAIN.into(),
                SnapshotRef {
                    snapshot_id,
                    kind: RefKind::Branch,
                    min_snapshots_to_keep: None,
                    max_snapshot_age_ms: None,
                    max_ref_age_ms: None,
                },
            );
        }
        Ok(metadata)
    }

    pub(super) fn to_bytes(&self) -> Result<Vec<u8>, CatalogError> {
        serde_json::to_vec(self)
            .map_err(|error| CatalogError::Internal(format!("Encoding failed: {error}")))
    }

    pub(super) fn validate_managed_storage(&self, repository: Uuid) -> Result<(), CatalogError> {
        builder::validate_structure(self)?;
        if self.location != tree::table_location(repository, self.table_uuid) {
            return Err(invalid(
                "Iceberg metadata names an unexpected table location",
            ));
        }
        if self.properties.get(GC_ENABLED).map(String::as_str) != Some("false") {
            return Err(invalid("Managed table metadata requires gc.enabled=false"));
        }
        for (key, value) in &self.properties {
            builder::check_property(key, Some(value))?;
        }
        for previous in &self.metadata_log {
            if !tree::Pointer::from_location(repository, &previous.metadata_file)
                .is_some_and(|pointer| pointer.table_uuid == self.table_uuid)
            {
                return Err(invalid("The metadata log names a file outside this table"));
            }
        }
        if self
            .snapshots
            .iter()
            .any(|snapshot| snapshot.key_id.is_some())
        {
            return Err(invalid(
                "Encrypted Iceberg manifests require a configured Iceberg key manager",
            ));
        }
        if self.format_version == ROW_LINEAGE_VERSION {
            self.validate_row_lineage()?;
            let mut ids = std::collections::BTreeSet::new();
            for key in &self.encryption_keys {
                key.validate()?;
                if !ids.insert(&key.key_id) {
                    return Err(invalid("Duplicate Iceberg encryption key ID"));
                }
            }
        } else if !self.encryption_keys.is_empty() {
            return Err(invalid(
                "Iceberg encryption key metadata requires format version 3",
            ));
        }
        Ok(())
    }

    fn validate_snapshots(&self) -> Result<(), CatalogError> {
        let mut snapshots = BTreeMap::new();
        let mut sequences = std::collections::BTreeSet::new();
        if self.last_sequence_number < 0 {
            return Err(invalid("Negative Iceberg last-sequence-number"));
        }
        for snapshot in &self.snapshots {
            let sequence = snapshot.sequence_number;
            // Retained v1 snapshots can share zero after an upgrade.
            // Positive sequence numbers belong to exactly one snapshot.
            if sequence < 0
                || sequence > self.last_sequence_number
                || (sequence == 0 && snapshot.first_row_id.is_some())
                || (sequence > 0 && !sequences.insert(sequence))
                || snapshots.insert(snapshot.snapshot_id, sequence).is_some()
            {
                return Err(invalid(
                    "Invalid or duplicate Iceberg snapshot ID or sequence number",
                ));
            }
        }
        if self
            .current_snapshot_id
            .is_some_and(|id| !snapshots.contains_key(&id))
            || self
                .refs
                .values()
                .any(|reference| !snapshots.contains_key(&reference.snapshot_id))
        {
            return Err(invalid("Table metadata references missing snapshots"));
        }
        for (name, reference) in &self.refs {
            if name == MAIN
                && (reference.kind != RefKind::Branch
                    || Some(reference.snapshot_id) != self.current_snapshot_id)
            {
                return Err(invalid(
                    "Iceberg main must be a branch at the current snapshot",
                ));
            }
            if reference.max_ref_age_ms.is_some_and(|age| age <= 0)
                || reference.max_snapshot_age_ms.is_some_and(|age| age <= 0)
                || reference
                    .min_snapshots_to_keep
                    .is_some_and(|count| count <= 0)
                || (reference.kind == RefKind::Tag
                    && (reference.min_snapshots_to_keep.is_some()
                        || reference.max_snapshot_age_ms.is_some()))
            {
                return Err(invalid("Invalid Iceberg snapshot reference retention"));
            }
        }
        for snapshot in &self.snapshots {
            if let Some(id) = snapshot.parent_snapshot_id
                && let Some(&parent) = snapshots.get(&id)
                && (id == snapshot.snapshot_id
                    || (parent > 0 && parent >= snapshot.sequence_number))
            {
                return Err(invalid("Invalid Iceberg parent sequence"));
            }
        }
        Ok(())
    }

    fn validate_row_lineage(&self) -> Result<(), CatalogError> {
        let next = self
            .next_row_id
            .filter(|next| *next >= 0)
            .ok_or_else(|| invalid("Iceberg v3 metadata needs a nonnegative next-row-id"))?;
        let mut snapshots: Vec<_> = self.snapshots.iter().collect();
        snapshots.sort_unstable_by_key(|snapshot| snapshot.sequence_number);
        let mut end = None;
        for snapshot in snapshots {
            match (snapshot.first_row_id, snapshot.added_rows) {
                (None, None) if end.is_none() => {}
                (Some(first), Some(added))
                    if first >= end.unwrap_or(0)
                        && added >= 0
                        && first.checked_add(added).is_some_and(|last| last <= next) =>
                {
                    end = first.checked_add(added);
                }
                _ => return Err(invalid("Invalid Iceberg v3 snapshot row range")),
            }
        }
        Ok(())
    }

    /// The metadata of a new table as `request` describes it, at the
    /// location the catalog assigns. It runs the updates of a staged
    /// create, so both ways of creating a table agree.
    pub(super) fn create(
        repository: Uuid,
        table: Uuid,
        request: &CreateTable,
        now_ms: i64,
    ) -> Result<Self, CatalogError> {
        let location = tree::table_location(repository, table);
        if request
            .location
            .as_deref()
            .is_some_and(|requested| requested.trim_end_matches('/') != location)
        {
            return Err(invalid(format!(
                "The catalog assigns table locations; this table's is {location}"
            )));
        }
        let mut properties = request.properties.clone();
        let format_version = match properties.remove(FORMAT_VERSION_PROPERTY).as_deref() {
            None | Some("2") => FORMAT_VERSION,
            Some("3") => ROW_LINEAGE_VERSION,
            Some(version) => {
                return Err(invalid(format!(
                    "Table format version {version} is not supported; use 2 or 3"
                )));
            }
        };
        properties
            .entry(GC_ENABLED.to_owned())
            .or_insert_with(|| "false".to_owned());
        let mut schema = request.schema.clone();
        let mut spec = request
            .partition_spec
            .clone()
            .unwrap_or_else(|| serde_json::json!({"spec-id": 0, "fields": []}));
        let mut sort_order = request
            .write_order
            .clone()
            .unwrap_or_else(|| serde_json::json!({"order-id": 0, "fields": []}));
        schema::assign_ids(&mut schema, &mut spec, &mut sort_order)?;
        let updates = [
            Update::UpgradeFormatVersion { format_version },
            Update::AddSchema {
                schema,
                last_column_id: None,
            },
            Update::SetCurrentSchema { schema_id: -1 },
            Update::AddSpec { spec },
            Update::SetDefaultSpec { spec_id: -1 },
            Update::AddSortOrder { sort_order },
            Update::SetDefaultSortOrder { sort_order_id: -1 },
            Update::SetProperties {
                updates: properties,
            },
        ];
        let mut builder = Builder::empty(repository, table, location, now_ms);
        for update in updates {
            builder.apply(update)?;
        }
        builder
            .finish()?
            .map(|built| built.metadata)
            .ok_or_else(|| CatalogError::Internal("Table creation changed nothing".to_owned()))
    }

    /// Records the metadata file this metadata replaces, keeping the
    /// table's `write.metadata.previous-versions-max` newest entries.
    pub(super) fn record_previous(&mut self, location: String, timestamp_ms: i64) {
        self.metadata_log.push(MetadataLogEntry {
            timestamp_ms,
            metadata_file: location,
        });
        let retained = self
            .properties
            .get(PREVIOUS_VERSIONS_MAX)
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(DEFAULT_PREVIOUS_VERSIONS)
            .max(1);
        let excess = self.metadata_log.len().saturating_sub(retained);
        self.metadata_log.drain(..excess);
    }
}

/// Checks a requirement against the table's metadata, or against `None`
/// when the table does not exist.
pub(super) fn check(
    base: Option<&TableMetadata>,
    requirement: &Requirement,
) -> Result<(), CatalogError> {
    let Some(base) = base else {
        return match requirement {
            Requirement::AssertCreate => Ok(()),
            _ => Err(requirement_failed("the table does not exist")),
        };
    };
    let mismatch = |name: &str, expected: i64, actual: i64| -> Result<(), CatalogError> {
        if expected == actual {
            return Ok(());
        }
        Err(requirement_failed(format!(
            "{name} is {actual}, expected {expected}"
        )))
    };
    match requirement {
        Requirement::AssertCreate => Err(requirement_failed("the table already exists")),
        Requirement::AssertTableUuid { uuid } if *uuid != base.table_uuid => {
            Err(requirement_failed(format!(
                "the table UUID is {}, expected {uuid}",
                base.table_uuid
            )))
        }
        Requirement::AssertTableUuid { .. } => Ok(()),
        Requirement::AssertRefSnapshotId {
            reference,
            snapshot_id,
        } => {
            let actual = base.refs.get(reference).map(|current| current.snapshot_id);
            if actual == *snapshot_id {
                return Ok(());
            }
            let show =
                |id: Option<i64>| id.map_or_else(|| "absent".to_owned(), |id| id.to_string());
            Err(requirement_failed(format!(
                "ref {reference} is {}, expected {}",
                show(actual),
                show(*snapshot_id)
            )))
        }
        Requirement::AssertLastAssignedFieldId {
            last_assigned_field_id,
        } => mismatch(
            "the last assigned field ID",
            (*last_assigned_field_id).into(),
            base.last_column_id.into(),
        ),
        Requirement::AssertCurrentSchemaId { current_schema_id } => mismatch(
            "the current schema ID",
            (*current_schema_id).into(),
            base.current_schema_id.into(),
        ),
        Requirement::AssertLastAssignedPartitionId {
            last_assigned_partition_id,
        } => mismatch(
            "the last assigned partition ID",
            (*last_assigned_partition_id).into(),
            base.last_partition_id.into(),
        ),
        Requirement::AssertDefaultSpecId { default_spec_id } => mismatch(
            "the default spec ID",
            (*default_spec_id).into(),
            base.default_spec_id.into(),
        ),
        Requirement::AssertDefaultSortOrderId {
            default_sort_order_id,
        } => mismatch(
            "the default sort order ID",
            (*default_sort_order_id).into(),
            base.default_sort_order_id.into(),
        ),
    }
}

#[cfg(test)]
mod tests;
