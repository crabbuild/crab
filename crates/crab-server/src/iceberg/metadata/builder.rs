//! Applies table updates the way Iceberg Java's metadata builder does.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;
use uuid::Uuid;

use super::{
    FORMAT_VERSION, FORMAT_VERSION_PROPERTY, GC_ENABLED, MAIN, PARTITION_DATA_ID_START,
    RELOCATING_PROPERTIES, RefKind, Snapshot, SnapshotLogEntry, SnapshotRef, TableMetadata, Update,
    invalid,
};
use crate::iceberg::{error::CatalogError, tree};

/// Metadata that a commit changed.
pub(in crate::iceberg) struct Built {
    pub(in crate::iceberg) metadata: TableMetadata,
    /// Snapshots the commit added, for its checks and its Git message.
    pub(in crate::iceberg) added: Vec<Snapshot>,
}

/// Applies updates to one table's metadata. An ID of `-1` names the schema,
/// spec, or sort order this commit added last.
pub(in crate::iceberg) struct Builder {
    metadata: TableMetadata,
    repository: Uuid,
    now_ms: i64,
    changed: bool,
    last_updated: Option<i64>,
    last_added_schema: Option<i32>,
    last_added_spec: Option<i32>,
    last_added_order: Option<i32>,
    added: Vec<Snapshot>,
}

impl Builder {
    pub(in crate::iceberg) fn new(base: TableMetadata, repository: Uuid, now_ms: i64) -> Self {
        Self {
            metadata: base,
            repository,
            now_ms,
            changed: false,
            last_updated: None,
            last_added_schema: None,
            last_added_spec: None,
            last_added_order: None,
            added: Vec::new(),
        }
    }

    /// A table with no schema, spec, or sort order yet, which creation and
    /// staged-create commits fill in.
    pub(in crate::iceberg) fn empty(
        repository: Uuid,
        table: Uuid,
        location: String,
        now_ms: i64,
    ) -> Self {
        let mut builder = Self::new(
            TableMetadata {
                format_version: FORMAT_VERSION,
                table_uuid: table,
                location,
                last_sequence_number: 0,
                last_updated_ms: now_ms,
                last_column_id: 0,
                current_schema_id: -1,
                schemas: Vec::new(),
                default_spec_id: -1,
                partition_specs: Vec::new(),
                last_partition_id: PARTITION_DATA_ID_START - 1,
                default_sort_order_id: -1,
                sort_orders: Vec::new(),
                properties: Default::default(),
                current_snapshot_id: None,
                refs: Default::default(),
                snapshots: Vec::new(),
                statistics: Vec::new(),
                partition_statistics: Vec::new(),
                snapshot_log: Vec::new(),
                metadata_log: Vec::new(),
                next_row_id: None,
                encryption_keys: Vec::new(),
                extra: Default::default(),
            },
            repository,
            now_ms,
        );
        builder.changed = true;
        builder
    }

    pub(in crate::iceberg) fn apply(&mut self, update: Update) -> Result<(), CatalogError> {
        match update {
            Update::AssignUuid { uuid } if uuid == self.metadata.table_uuid => Ok(()),
            Update::AssignUuid { .. } => Err(invalid(
                "The catalog assigns table UUIDs; assign-uuid must name this table's UUID",
            )),
            Update::UpgradeFormatVersion { format_version } => {
                match format_version.cmp(&self.metadata.format_version) {
                    std::cmp::Ordering::Equal => Ok(()),
                    std::cmp::Ordering::Less => {
                        Err(invalid("Table format versions cannot be downgraded"))
                    }
                    std::cmp::Ordering::Greater if format_version == super::ROW_LINEAGE_VERSION => {
                        self.metadata.format_version = format_version;
                        self.metadata.next_row_id = Some(0);
                        self.changed = true;
                        Ok(())
                    }
                    std::cmp::Ordering::Greater => Err(invalid(format!(
                        "Table format version {format_version} is not supported yet"
                    ))),
                }
            }
            Update::AddSchema {
                schema,
                last_column_id,
            } => self.add_schema(schema, last_column_id),
            Update::SetCurrentSchema { schema_id } => {
                let id = last_added(schema_id, self.last_added_schema, "schema")?;
                require(&self.metadata.schemas, "schema-id", id, "Schema")?;
                self.set(|metadata| &mut metadata.current_schema_id, id);
                Ok(())
            }
            Update::AddSpec { spec } => self.add_spec(spec),
            Update::SetDefaultSpec { spec_id } => {
                let id = last_added(spec_id, self.last_added_spec, "partition spec")?;
                require(
                    &self.metadata.partition_specs,
                    "spec-id",
                    id,
                    "Partition spec",
                )?;
                self.set(|metadata| &mut metadata.default_spec_id, id);
                Ok(())
            }
            Update::AddSortOrder { sort_order } => self.add_sort_order(sort_order),
            Update::SetDefaultSortOrder { sort_order_id } => {
                let id = last_added(sort_order_id, self.last_added_order, "sort order")?;
                require(&self.metadata.sort_orders, "order-id", id, "Sort order")?;
                self.set(|metadata| &mut metadata.default_sort_order_id, id);
                Ok(())
            }
            Update::AddSnapshot { snapshot } => self.add_snapshot(snapshot),
            Update::SetSnapshotRef {
                ref_name,
                kind,
                snapshot_id,
                min_snapshots_to_keep,
                max_snapshot_age_ms,
                max_ref_age_ms,
            } => self.set_ref(
                ref_name,
                SnapshotRef {
                    snapshot_id,
                    kind,
                    min_snapshots_to_keep,
                    max_snapshot_age_ms,
                    max_ref_age_ms,
                },
            ),
            Update::RemoveSnapshots { snapshot_ids } => {
                self.remove_snapshots(&snapshot_ids.into_iter().collect());
                Ok(())
            }
            Update::RemoveSnapshotRef { ref_name } => {
                self.remove_ref(&ref_name);
                Ok(())
            }
            Update::SetLocation { location }
                if location.trim_end_matches('/') == self.metadata.location =>
            {
                Ok(())
            }
            Update::SetLocation { .. } => Err(invalid(format!(
                "The catalog assigns table locations; this table's is {}",
                self.metadata.location
            ))),
            Update::SetProperties { updates } => {
                for (key, value) in &updates {
                    check_property(key, Some(value))?;
                }
                for (key, value) in updates {
                    if self.metadata.properties.get(&key) != Some(&value) {
                        self.metadata.properties.insert(key, value);
                        self.changed = true;
                    }
                }
                Ok(())
            }
            Update::RemoveProperties { removals } => {
                for key in &removals {
                    check_property(key, None)?;
                }
                for key in removals {
                    self.changed |= self.metadata.properties.remove(&key).is_some();
                }
                Ok(())
            }
            Update::SetStatistics {
                snapshot_id,
                statistics,
            } => {
                let id = snapshot_of(&statistics)?;
                if snapshot_id.is_some_and(|requested| requested != id) {
                    return Err(invalid("The statistics belong to another snapshot"));
                }
                self.check_statistics_path(&statistics)?;
                replace_for_snapshot(&mut self.metadata.statistics, id, Some(statistics));
                self.changed = true;
                Ok(())
            }
            Update::RemoveStatistics { snapshot_id } => {
                self.changed |=
                    replace_for_snapshot(&mut self.metadata.statistics, snapshot_id, None);
                Ok(())
            }
            Update::SetPartitionStatistics {
                partition_statistics,
            } => {
                let id = snapshot_of(&partition_statistics)?;
                self.check_statistics_path(&partition_statistics)?;
                replace_for_snapshot(
                    &mut self.metadata.partition_statistics,
                    id,
                    Some(partition_statistics),
                );
                self.changed = true;
                Ok(())
            }
            Update::RemovePartitionStatistics { snapshot_id } => {
                self.changed |= replace_for_snapshot(
                    &mut self.metadata.partition_statistics,
                    snapshot_id,
                    None,
                );
                Ok(())
            }
            Update::RemovePartitionSpecs { spec_ids } => {
                if spec_ids.contains(&self.metadata.default_spec_id) {
                    return Err(invalid("The default partition spec cannot be removed"));
                }
                self.changed |=
                    remove_ids(&mut self.metadata.partition_specs, "spec-id", &spec_ids);
                Ok(())
            }
            Update::RemoveSchemas { schema_ids } => {
                if schema_ids.contains(&self.metadata.current_schema_id) {
                    return Err(invalid("The current schema cannot be removed"));
                }
                self.changed |= remove_ids(&mut self.metadata.schemas, "schema-id", &schema_ids);
                Ok(())
            }
            Update::AddEncryptionKey { encryption_key } => {
                if self.metadata.format_version != super::ROW_LINEAGE_VERSION {
                    return Err(invalid(
                        "Iceberg encryption key metadata requires format version 3",
                    ));
                }
                encryption_key.validate()?;
                if !self
                    .metadata
                    .encryption_keys
                    .iter()
                    .any(|key| key.key_id == encryption_key.key_id)
                {
                    self.metadata.encryption_keys.push(encryption_key);
                    self.changed = true;
                }
                Ok(())
            }
            Update::RemoveEncryptionKey { key_id } => {
                let keys = &mut self.metadata.encryption_keys;
                let previous = keys.len();
                keys.retain(|key| key.key_id != key_id);
                self.changed |= keys.len() != previous;
                Ok(())
            }
            Update::Unsupported => Err(invalid("This catalog does not support that table update")),
        }
    }

    /// The changed metadata, or `None` when the updates changed nothing.
    pub(in crate::iceberg) fn finish(mut self) -> Result<Option<Built>, CatalogError> {
        validate_defaults(&self.metadata)?;
        if self.metadata.properties.get(GC_ENABLED).map(String::as_str) != Some("false") {
            self.metadata
                .properties
                .insert(GC_ENABLED.to_owned(), "false".to_owned());
            self.changed = true;
        }
        if !self.changed {
            return Ok(None);
        }
        // Publication reconciles v3 deletes with the actual parent. A
        // newly submitted edge must still be provable after all updates.
        for snapshot in &self.added {
            if snapshot.first_row_id.is_some()
                && let Some(parent) = snapshot.parent_snapshot_id
                && !self
                    .metadata
                    .snapshots
                    .iter()
                    .any(|s| s.snapshot_id == parent)
            {
                return Err(invalid("New v3 snapshot requires its retained parent"));
            }
        }
        self.prune_snapshot_log();
        self.metadata.last_updated_ms = self.last_updated.unwrap_or(self.now_ms);
        Ok(Some(Built {
            metadata: self.metadata,
            added: self.added,
        }))
    }

    fn set(&mut self, field: impl FnOnce(&mut TableMetadata) -> &mut i32, value: i32) {
        let slot = field(&mut self.metadata);
        if *slot != value {
            *slot = value;
            self.changed = true;
        }
    }

    fn add_schema(
        &mut self,
        schema: Value,
        last_column_id: Option<i32>,
    ) -> Result<(), CatalogError> {
        let highest = field_ids(&schema)?.last().copied().unwrap_or(0);
        if last_column_id.is_some_and(|last| last < self.metadata.last_column_id) {
            return Err(invalid("The last column ID cannot decrease"));
        }
        let id = self.add_unique(&schema, "schema-id", 0, |metadata| &mut metadata.schemas)?;
        let last = self
            .metadata
            .last_column_id
            .max(highest)
            .max(last_column_id.unwrap_or(0));
        self.set(|metadata| &mut metadata.last_column_id, last);
        self.last_added_schema = Some(id);
        Ok(())
    }

    fn add_spec(&mut self, spec: Value) -> Result<(), CatalogError> {
        let spec_fields = fields(&spec)?;
        // An unpartitioned spec has nothing to bind, so staged creates can
        // add it before selecting their current schema.
        let columns = if spec_fields.is_empty() {
            Vec::new()
        } else {
            self.current_columns()?
        };
        let mut next = self.metadata.last_partition_id + 1;
        let mut highest = PARTITION_DATA_ID_START - 1;
        let mut assigned = Vec::new();
        for field in spec_fields {
            let mut field = field
                .as_object()
                .cloned()
                .ok_or_else(|| invalid("A partition field must be an object"))?;
            let source =
                source_id(&field).ok_or_else(|| invalid("A partition field needs a source-id"))?;
            if !columns.contains(&source) {
                return Err(invalid(format!(
                    "Partition source column {source} is not in the current schema"
                )));
            }
            let id = field.get("field-id").and_then(as_id).unwrap_or_else(|| {
                next += 1;
                next - 1
            });
            field.insert("field-id".to_owned(), id.into());
            highest = highest.max(id);
            assigned.push(Value::Object(field));
        }
        let mut spec = spec;
        if let Some(object) = spec.as_object_mut() {
            object.insert("fields".to_owned(), Value::Array(assigned));
        }
        let id = self.add_unique(&spec, "spec-id", 0, |metadata| {
            &mut metadata.partition_specs
        })?;
        let last = self.metadata.last_partition_id.max(highest);
        self.set(|metadata| &mut metadata.last_partition_id, last);
        self.last_added_spec = Some(id);
        Ok(())
    }

    fn add_sort_order(&mut self, order: Value) -> Result<(), CatalogError> {
        let sort_fields = fields(&order)?;
        // The unsorted order is always ID 0; sorted orders start at 1.
        if sort_fields.is_empty() {
            if find(&self.metadata.sort_orders, "order-id", 0).is_none() {
                self.metadata
                    .sort_orders
                    .push(with_id(&order, "order-id", 0)?);
                self.changed = true;
            }
            self.last_added_order = Some(0);
            return Ok(());
        }
        let columns = self.current_columns()?;
        for field in sort_fields {
            let source = field.as_object().and_then(source_id);
            if !source.is_some_and(|id| columns.contains(&id)) {
                return Err(invalid(
                    "A sort field's source column is not in the current schema",
                ));
            }
        }
        let id = self.add_unique(&order, "order-id", 1, |metadata| &mut metadata.sort_orders)?;
        self.last_added_order = Some(id);
        Ok(())
    }

    /// Adds `value` unless an equal one exists, returning its ID. A new item
    /// keeps its own ID when that is free and at least `minimum`.
    fn add_unique(
        &mut self,
        value: &Value,
        key: &str,
        minimum: i32,
        list: impl Fn(&mut TableMetadata) -> &mut Vec<Value>,
    ) -> Result<i32, CatalogError> {
        let items = list(&mut self.metadata);
        let without = |value: &Value| {
            let mut object = value.as_object().cloned().unwrap_or_default();
            object.remove(key);
            object
        };
        let wanted = without(value);
        if let Some(id) = items
            .iter()
            .find(|item| without(item) == wanted)
            .and_then(|item| id_of(item, key))
        {
            return Ok(id);
        }
        let used: BTreeSet<i32> = items.iter().filter_map(|item| id_of(item, key)).collect();
        let id = match id_of(value, key) {
            Some(id) if id >= minimum && !used.contains(&id) => id,
            _ => used.last().map_or(minimum, |last| (last + 1).max(minimum)),
        };
        items.push(with_id(value, key, id)?);
        self.changed = true;
        Ok(id)
    }

    fn add_snapshot(&mut self, snapshot: Snapshot) -> Result<(), CatalogError> {
        if self
            .metadata
            .snapshots
            .iter()
            .any(|existing| existing.snapshot_id == snapshot.snapshot_id)
        {
            return Err(invalid(format!(
                "Snapshot {} already exists",
                snapshot.snapshot_id
            )));
        }
        if (self.metadata.next_row_id.is_some() || snapshot.parent_snapshot_id.is_some())
            && snapshot.sequence_number <= self.metadata.last_sequence_number
        {
            return Err(invalid(format!(
                "Snapshot sequence number {} is not after {}",
                snapshot.sequence_number, self.metadata.last_sequence_number
            )));
        }
        if !matches!(
            snapshot.operation(),
            "append" | "replace" | "overwrite" | "delete"
        ) {
            return Err(invalid("A snapshot summary needs a known operation"));
        }
        if tree::storage_key(self.repository, &snapshot.manifest_list).is_none() {
            return Err(invalid(
                "A snapshot's manifest list must be in this repository's table storage",
            ));
        }
        if let Some(next) = self.metadata.next_row_id {
            if snapshot.first_row_id != Some(next) {
                return Err(super::requirement_failed(format!(
                    "the snapshot's first-row-id must be the table's current next-row-id ({next})"
                )));
            }
            let added = snapshot
                .added_rows
                .filter(|rows| *rows >= 0)
                .ok_or_else(|| invalid("An Iceberg v3 snapshot requires nonnegative added-rows"))?;
            self.metadata.next_row_id =
                Some(next.checked_add(added).ok_or_else(|| {
                    invalid("The snapshot's row range exceeds the maximum row ID")
                })?);
        }
        self.metadata.last_sequence_number = snapshot.sequence_number;
        self.last_updated = Some(snapshot.timestamp_ms);
        self.metadata.snapshots.push(snapshot.clone());
        self.added.push(snapshot);
        self.changed = true;
        Ok(())
    }

    fn set_ref(&mut self, name: String, reference: SnapshotRef) -> Result<(), CatalogError> {
        if self.metadata.refs.get(&name) == Some(&reference) {
            return Ok(());
        }
        let Some(snapshot) = self
            .metadata
            .snapshots
            .iter()
            .find(|snapshot| snapshot.snapshot_id == reference.snapshot_id)
        else {
            return Err(invalid(format!(
                "Ref {name} names unknown snapshot {}",
                reference.snapshot_id
            )));
        };
        if self
            .added
            .iter()
            .any(|added| added.snapshot_id == reference.snapshot_id)
        {
            self.last_updated = Some(snapshot.timestamp_ms);
        }
        if name == MAIN {
            if reference.kind != RefKind::Branch {
                return Err(invalid("The main ref must be a branch"));
            }
            self.metadata.current_snapshot_id = Some(reference.snapshot_id);
            self.metadata.snapshot_log.push(SnapshotLogEntry {
                timestamp_ms: self.last_updated.unwrap_or(self.now_ms),
                snapshot_id: reference.snapshot_id,
            });
        }
        self.metadata.refs.insert(name, reference);
        self.changed = true;
        Ok(())
    }

    fn remove_ref(&mut self, name: &str) {
        if self.metadata.refs.remove(name).is_none() {
            return;
        }
        if name == MAIN {
            self.metadata.current_snapshot_id = None;
        }
        self.changed = true;
    }

    fn remove_snapshots(&mut self, ids: &BTreeSet<i64>) {
        let metadata = &mut self.metadata;
        let before = metadata.snapshots.len();
        metadata
            .snapshots
            .retain(|snapshot| !ids.contains(&snapshot.snapshot_id));
        if metadata.snapshots.len() == before {
            return;
        }
        for id in ids {
            replace_for_snapshot(&mut metadata.statistics, *id, None);
            replace_for_snapshot(&mut metadata.partition_statistics, *id, None);
        }
        let dangling: Vec<String> = metadata
            .refs
            .iter()
            .filter(|(_, reference)| ids.contains(&reference.snapshot_id))
            .map(|(name, _)| name.clone())
            .collect();
        for name in dangling {
            self.remove_ref(&name);
        }
        self.changed = true;
    }

    /// Drops snapshot log entries as Iceberg Java does: a snapshot this
    /// commit added but did not leave current never was current, and an
    /// entry for a removed snapshot drops the history before it, which could
    /// otherwise describe states the table never had.
    fn prune_snapshot_log(&mut self) {
        let metadata = &mut self.metadata;
        let existing: BTreeSet<i64> = metadata
            .snapshots
            .iter()
            .map(|snapshot| snapshot.snapshot_id)
            .collect();
        let mut log = Vec::new();
        for entry in std::mem::take(&mut metadata.snapshot_log) {
            if !existing.contains(&entry.snapshot_id) {
                log.clear();
                continue;
            }
            let intermediate = Some(entry.snapshot_id) != metadata.current_snapshot_id
                && self
                    .added
                    .iter()
                    .any(|added| added.snapshot_id == entry.snapshot_id);
            if !intermediate {
                log.push(entry);
            }
        }
        metadata.snapshot_log = log;
    }

    /// Field IDs of the current schema, which new specs and orders reference.
    fn current_columns(&self) -> Result<Vec<i32>, CatalogError> {
        let current = find(
            &self.metadata.schemas,
            "schema-id",
            self.metadata.current_schema_id,
        )
        .ok_or_else(|| invalid("Set a current schema before a partition spec or sort order"))?;
        field_ids(current)
    }

    fn check_statistics_path(&self, statistics: &Value) -> Result<(), CatalogError> {
        let path = statistics
            .get("statistics-path")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("Statistics need a statistics-path"))?;
        if tree::storage_key(self.repository, path).is_none() {
            return Err(invalid(
                "Statistics files must be in this repository's table storage",
            ));
        }
        Ok(())
    }
}

impl TableMetadata {
    pub(in crate::iceberg) fn partition_ids(
        &self,
    ) -> Result<BTreeMap<i32, BTreeSet<i32>>, CatalogError> {
        let mut specs = BTreeMap::new();
        for spec in &self.partition_specs {
            let spec_id = id_of(spec, "spec-id")
                .filter(|id| *id >= 0)
                .ok_or_else(|| invalid("Invalid Iceberg partition spec ID"))?;
            let mut ids = BTreeSet::new();
            for field in fields(spec)? {
                let id = id_of(field, "field-id")
                    .filter(|id| *id >= 0)
                    .ok_or_else(|| invalid("Invalid Iceberg partition field ID"))?;
                if !ids.insert(id) {
                    return Err(invalid("Duplicate Iceberg partition field ID"));
                }
            }
            if specs.insert(spec_id, ids).is_some() {
                return Err(invalid("Duplicate Iceberg partition spec ID"));
            }
        }
        Ok(specs)
    }
}

pub(super) fn validate_defaults(metadata: &TableMetadata) -> Result<(), CatalogError> {
    require(
        &metadata.schemas,
        "schema-id",
        metadata.current_schema_id,
        "Current schema",
    )?;
    require(
        &metadata.partition_specs,
        "spec-id",
        metadata.default_spec_id,
        "Default partition spec",
    )?;
    require(
        &metadata.sort_orders,
        "order-id",
        metadata.default_sort_order_id,
        "Default sort order",
    )
}

/// Resolves `-1` to the item this commit added last.
fn last_added(id: i32, added: Option<i32>, kind: &str) -> Result<i32, CatalogError> {
    if id != -1 {
        return Ok(id);
    }
    added.ok_or_else(|| invalid(format!("No {kind} was added, so -1 names nothing")))
}

pub(super) fn check_property(key: &str, value: Option<&str>) -> Result<(), CatalogError> {
    if key == GC_ENABLED && value != Some("false") {
        return Err(invalid(
            "gc.enabled stays false: other refs and history may still read files that \
             one branch's metadata drops",
        ));
    }
    if RELOCATING_PROPERTIES.contains(&key) {
        return Err(invalid(format!(
            "{key} would move files out of the table's location"
        )));
    }
    if key == "encryption.key-id" && value.is_some() {
        return Err(invalid(
            "Encrypted Iceberg manifests require a configured Iceberg key manager",
        ));
    }
    if key == FORMAT_VERSION_PROPERTY && value.is_some() {
        return Err(invalid(
            "Use upgrade-format-version to change the format version",
        ));
    }
    Ok(())
}

fn as_id(value: &Value) -> Option<i32> {
    value.as_i64().and_then(|id| i32::try_from(id).ok())
}

fn id_of(value: &Value, key: &str) -> Option<i32> {
    value.get(key).and_then(as_id)
}

fn source_id(field: &serde_json::Map<String, Value>) -> Option<i32> {
    field.get("source-id").and_then(as_id)
}

fn find<'a>(items: &'a [Value], key: &str, id: i32) -> Option<&'a Value> {
    items.iter().find(|item| id_of(item, key) == Some(id))
}

fn require(items: &[Value], key: &str, id: i32, kind: &str) -> Result<(), CatalogError> {
    find(items, key, id)
        .map(|_| ())
        .ok_or_else(|| invalid(format!("{kind} {id} does not exist")))
}

/// Removes the items with the given IDs, reporting a change.
fn remove_ids(items: &mut Vec<Value>, key: &str, ids: &[i32]) -> bool {
    let before = items.len();
    items.retain(|item| id_of(item, key).is_none_or(|id| !ids.contains(&id)));
    items.len() != before
}

fn fields(value: &Value) -> Result<&Vec<Value>, CatalogError> {
    value
        .get("fields")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("Expected an object with a fields list"))
}

/// `value` with `key` set to `id`.
fn with_id(value: &Value, key: &str, id: i32) -> Result<Value, CatalogError> {
    let mut object = value
        .as_object()
        .cloned()
        .ok_or_else(|| invalid("Expected a JSON object"))?;
    object.insert(key.to_owned(), id.into());
    Ok(Value::Object(object))
}

/// Every field ID a schema assigns, sorted, refusing duplicates.
fn field_ids(schema: &Value) -> Result<Vec<i32>, CatalogError> {
    fn id(object: &serde_json::Map<String, Value>, key: &str) -> Result<i32, CatalogError> {
        object
            .get(key)
            .and_then(as_id)
            .filter(|id| *id >= 0)
            .ok_or_else(|| invalid(format!("A schema type needs a valid {key}")))
    }
    fn child<'a>(
        object: &'a serde_json::Map<String, Value>,
        key: &str,
    ) -> Result<&'a Value, CatalogError> {
        object
            .get(key)
            .ok_or_else(|| invalid(format!("A schema type needs a {key}")))
    }
    fn visit(kind: &Value, ids: &mut Vec<i32>) -> Result<(), CatalogError> {
        let Some(object) = kind.as_object() else {
            return if kind.is_string() {
                Ok(())
            } else {
                Err(invalid("A schema type must be a name or an object"))
            };
        };
        match object.get("type").and_then(Value::as_str) {
            Some("struct") => {
                for field in fields(kind)? {
                    let field = field
                        .as_object()
                        .ok_or_else(|| invalid("A schema field must be an object"))?;
                    ids.push(id(field, "id")?);
                    visit(child(field, "type")?, ids)?;
                }
                Ok(())
            }
            Some("list") => {
                ids.push(id(object, "element-id")?);
                visit(child(object, "element")?, ids)
            }
            Some("map") => {
                ids.push(id(object, "key-id")?);
                ids.push(id(object, "value-id")?);
                visit(child(object, "key")?, ids)?;
                visit(child(object, "value")?, ids)
            }
            _ => Err(invalid("Unknown schema type")),
        }
    }
    if schema.get("type").and_then(Value::as_str) != Some("struct") {
        return Err(invalid("A schema must be a struct type"));
    }
    let mut ids = Vec::new();
    visit(schema, &mut ids)?;
    let count = ids.len();
    ids.sort_unstable();
    ids.dedup();
    if ids.len() != count {
        return Err(invalid("A schema assigns each field ID once"));
    }
    Ok(ids)
}

fn snapshot_of(statistics: &Value) -> Result<i64, CatalogError> {
    statistics
        .get("snapshot-id")
        .and_then(Value::as_i64)
        .ok_or_else(|| invalid("Statistics need a snapshot-id"))
}

/// Replaces or removes the entry for one snapshot, reporting a change.
fn replace_for_snapshot(entries: &mut Vec<Value>, snapshot: i64, entry: Option<Value>) -> bool {
    let before = entries.len();
    entries
        .retain(|existing| existing.get("snapshot-id").and_then(Value::as_i64) != Some(snapshot));
    let removed = entries.len() != before;
    match entry {
        Some(entry) => {
            entries.push(entry);
            true
        }
        None => removed,
    }
}
