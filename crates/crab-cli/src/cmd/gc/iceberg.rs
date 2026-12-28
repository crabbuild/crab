use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::Arc,
    time::{Duration, SystemTime},
};

use apache_avro::types::Value;
use crab_metadata::{
    capsule_protocol::{MAX_HISTORY_CHAIN_BYTES, MAX_HISTORY_CHAIN_SEGMENTS, load_history_chain},
    iceberg_avro,
};
use crab_read::capsule_protocol::CapsuleRepositoryView;
use crab_remote_git::{
    EntryKind, GitPath, OperationContext, OperationKind, RemoteGitRepository, RemoteGitRuntime,
    RepositoryIdentity, RepositoryOptions, Revision,
};
use crab_storage::{StorageError, Store, StoreLayout};
use gix_hash::ObjectId;
use object_store::{ObjectMeta, path::Path};
use serde::Deserialize;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::core::error::{CrabError, Result, check_cancelled};

const WRITE_GRACE: Duration = Duration::from_secs(3 * 24 * 60 * 60 + 1);
const METADATA_LIMIT: u64 = 50 * 1024 * 1024;
const AVRO_LIMIT: u64 = 32 * 1024 * 1024;
const POINTER_LIMIT: u64 = 8 * 1024 * 1024;
const WALK_LIMIT: usize = 1_000_000;

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct Pointer {
    table_uuid: Option<Uuid>,
    view_uuid: Option<Uuid>,
    metadata_location: String,
    format: Option<String>,
}

// Only storage-bearing fields enter the mark set. Iceberg refs point into the
// snapshot list, so visiting every snapshot also protects off-main histories.
#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct Metadata {
    format_version: u8,
    table_uuid: Option<Uuid>,
    view_uuid: Option<Uuid>,
    location: String,
    #[serde(default)]
    snapshots: Vec<Snapshot>,
    #[serde(default)]
    metadata_log: Vec<MetadataLog>,
    #[serde(default)]
    statistics: Vec<Statistics>,
    #[serde(default)]
    partition_statistics: Vec<Statistics>,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct Snapshot {
    manifest_list: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct MetadataLog {
    metadata_file: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct Statistics {
    statistics_path: String,
}

fn corrupt(path: impl ToString, reason: impl ToString) -> CrabError {
    CrabError::CorruptObject {
        path: path.to_string(),
        reason: reason.to_string(),
    }
}

struct Reachability<'a> {
    layout: &'a StoreLayout<Store>,
    bucket: String,
    cancel: &'a CancellationToken,
    pointers: HashSet<(ObjectId, bool)>,
    metadata: HashSet<Path>,
    avro: HashSet<(Path, bool)>,
    unreferenced: BTreeMap<Path, ObjectMeta>,
}

impl Reachability<'_> {
    fn path(&self, table: Uuid, location: &str) -> Result<Path> {
        let key = location
            .strip_prefix(&self.bucket)
            .and_then(|key| key.split_once('/'))
            .filter(|(id, path)| {
                *id == table.hyphenated().to_string()
                    && path.len() + id.len() < 1024
                    && !path.chars().any(char::is_control)
                    && path.split('/').all(|part| !matches!(part, "" | "." | ".."))
            })
            .map(|_| &location[self.bucket.len()..])
            .ok_or_else(|| corrupt(location, "Iceberg location escapes its repository or table"))?;
        Ok(self.layout.table_path(key))
    }

    async fn git(
        &mut self,
        repository: &RemoteGitRepository,
        operation: &OperationContext,
        mut pending: Vec<ObjectId>,
    ) -> Result<()> {
        for reference in &repository.refs().entries {
            match repository
                .resolve(&Revision::Reference(reference.name.clone()), operation)
                .await
            {
                Ok(revision) => pending.push(revision.commit),
                Err(crab_remote_git::Error::Revision {
                    reason: crab_remote_git::RevisionError::NotCommit,
                }) if reference.name.starts_with("refs/tags/") => {}
                Err(error) => return Err(error.into()),
            }
        }
        let root = GitPath::new(".iceberg")?;
        let mut seen = HashSet::new();
        let mut trees = HashSet::new();
        let mut catalog_trees = HashSet::new();
        while let Some(oid) = pending.pop() {
            check_cancelled(self.cancel)?;
            if !seen.insert(oid) {
                continue;
            }
            if seen.len() > WALK_LIMIT {
                return Err(corrupt(oid, "Iceberg GC commit traversal limit exceeded"));
            }
            let (snapshot, commit) = repository.snapshot_for_index(oid, operation).await?;
            pending.extend(commit.parents);
            if !trees.insert(commit.tree) {
                continue;
            }
            let Some(entry) = snapshot.entry(&root, operation).await? else {
                continue;
            };
            if entry.kind != EntryKind::Tree {
                return Err(corrupt(".iceberg", "expected a directory"));
            }
            if !catalog_trees.insert(entry.oid) {
                continue;
            }
            for entry in snapshot.list_tree_recursive(&root, operation).await? {
                let path = entry.path.as_bytes();
                if entry.kind == EntryKind::Tree || path.ends_with(b"/.namespace.json") {
                    continue;
                }
                let view = path.ends_with(b".view");
                if entry.kind != EntryKind::Blob || (!view && !path.ends_with(b".json")) {
                    return Err(corrupt(
                        String::from_utf8_lossy(path),
                        "unrecognized entry in the Iceberg catalog",
                    ));
                }
                if self.pointers.insert((entry.oid, view)) {
                    let blob = operation
                        .read_object_at_most(entry.oid, POINTER_LIMIT)
                        .await?
                        .ok_or_else(|| corrupt(entry.oid, "oversized Iceberg pointer"))?;
                    let pointer: Pointer = serde_json::from_slice(&blob.data)
                        .map_err(|error| corrupt(entry.oid, error))?;
                    let table = match (
                        view,
                        pointer.table_uuid,
                        pointer.view_uuid,
                        pointer.format.as_deref(),
                    ) {
                        (false, Some(table), None, Some("iceberg"))
                        | (true, None, Some(table), None) => table,
                        _ => return Err(corrupt(entry.oid, "invalid Iceberg pointer")),
                    };
                    self.table(table, pointer.metadata_location, view).await?;
                }
            }
        }
        Ok(())
    }

    async fn table(&mut self, table: Uuid, location: String, view: bool) -> Result<()> {
        let mut pending = vec![location];
        while let Some(location) = pending.pop() {
            check_cancelled(self.cancel)?;
            let path = self.path(table, &location)?;
            if !self.metadata.insert(path.clone()) {
                continue;
            }
            self.mark(path.clone())?;
            let (bytes, _) = self
                .layout
                .store()
                .get_with_etag_bounded(&path, METADATA_LIMIT)
                .await?;
            let metadata: Metadata =
                serde_json::from_slice(&bytes).map_err(|error| corrupt(&path, error))?;
            let expected = format!("{}{table}", self.bucket);
            let identity = if view {
                metadata.view_uuid
            } else {
                metadata.table_uuid
            };
            if identity != Some(table)
                || metadata.location != expected
                || !matches!(metadata.format_version, 1..=3)
            {
                return Err(corrupt(
                    &path,
                    "unexpected Iceberg metadata identity or version",
                ));
            }
            for file in metadata.metadata_log {
                pending.push(file.metadata_file);
            }
            for file in metadata
                .statistics
                .into_iter()
                .chain(metadata.partition_statistics)
            {
                self.mark(self.path(table, &file.statistics_path)?)?;
            }
            for snapshot in metadata.snapshots {
                for manifest in self.container(table, &snapshot.manifest_list, true).await? {
                    for file in self.container(table, &manifest, false).await? {
                        self.mark(self.path(table, &file)?)?;
                    }
                }
            }
        }
        Ok(())
    }

    fn mark(&mut self, path: Path) -> Result<()> {
        // The full fenced traversal still validates every path. Only eligible
        // objects need a mark, independent of how many young files are live.
        self.unreferenced.remove(&path);
        if self.metadata.len() + self.avro.len() > WALK_LIMIT {
            return Err(corrupt(
                &self.bucket,
                "Iceberg GC object traversal limit exceeded",
            ));
        }
        Ok(())
    }

    async fn container(&mut self, table: Uuid, location: &str, list: bool) -> Result<Vec<String>> {
        let path = self.path(table, location)?;
        if !self.avro.insert((path.clone(), list)) {
            return Ok(Vec::new());
        }
        self.mark(path.clone())?;
        let (bytes, _) = self
            .layout
            .store()
            .get_with_etag_bounded(&path, AVRO_LIMIT)
            .await?;
        tokio::task::spawn_blocking(move || {
            let mut paths = Vec::new();
            iceberg_avro::visit(&bytes, AVRO_LIMIT as usize, |entry| {
                let Value::Record(entry) = entry else {
                    return Err("expected an Iceberg manifest record".into());
                };
                let field = |name| {
                    entry
                        .iter()
                        .find(|(key, _)| key == name)
                        .map(|(_, value)| value)
                };
                let file = if list {
                    field("manifest_path")
                } else {
                    match field("status") {
                        Some(Value::Int(2)) => return Ok(()),
                        Some(Value::Int(0 | 1)) => {}
                        _ => return Err("invalid Iceberg manifest status".into()),
                    }
                    let Some(Value::Record(file)) = field("data_file") else {
                        return Err("missing Iceberg manifest data_file".into());
                    };
                    for (name, value) in file {
                        if name == "referenced_data_file" {
                            let value = match value {
                                Value::Union(_, value) => value.as_ref(),
                                value => value,
                            };
                            match value {
                                Value::String(target) => paths.push(target.to_owned()),
                                Value::Null => {}
                                _ => return Err("invalid Iceberg delete file target".into()),
                            }
                        }
                    }
                    file.iter()
                        .find(|(name, _)| name == "file_path")
                        .map(|(_, value)| value)
                };
                let Some(Value::String(file)) = file else {
                    return Err("missing Iceberg manifest file path".into());
                };
                paths.push(file.to_owned());
                Ok(())
            })
            .map_err(|error| corrupt(&path, error))?;
            Ok(paths)
        })
        .await
        .map_err(|error| CrabError::Internal(error.to_string()))?
    }
}

#[derive(Default)]
pub(super) struct Inventory {
    pub objects: Vec<ObjectMeta>,
    pub bytes: Option<super::IcebergBytes>,
}

/// Select candidates from the same pinned Git state and provider clock as the
/// repository sweep. A table only becomes eligible after a participating
/// writer has recorded its identity and the whole upload window has aged out.
pub(super) async fn candidates(
    layout: &StoreLayout<Store>,
    view: &CapsuleRepositoryView,
    now: SystemTime,
    grace: Duration,
    cancel: &CancellationToken,
) -> Result<Inventory> {
    let identity_path = layout.table_gc_identity_path();
    let (identity, _) = match layout
        .store()
        .get_with_etag_bounded(&identity_path, 16)
        .await
    {
        Ok(identity) => identity,
        Err(StorageError::NotFound { .. }) => return Ok(Inventory::default()),
        Err(error) => return Err(error.into()),
    };
    let id = Uuid::from_slice(&identity).map_err(|error| corrupt(&identity_path, error))?;
    if blake3::hash(id.as_bytes()).to_hex().as_str() != view.root().root().repository_id() {
        tracing::debug!(path = %identity_path, "Table storage is not bound to the repository root");
        return Ok(Inventory::default());
    }
    let cutoff = now
        .checked_sub(WRITE_GRACE.max(grace))
        .ok_or_else(|| corrupt(&identity_path, "invalid Iceberg GC provider time"))?;
    let table_root = layout.table_path("");
    let mut aged = BTreeMap::new();
    let mut aged_bytes = 0u64;
    let mut markers = HashMap::new();
    let mut bytes = super::IcebergBytes::default();
    let mut objects = layout.store().list_stream(&table_root);
    use futures_util::TryStreamExt;
    while let Some(object) = objects.try_next().await? {
        check_cancelled(cancel)?;
        if SystemTime::from(object.last_modified) >= cutoff {
            bytes.recent = bytes.recent.saturating_add(object.size);
            continue;
        }
        let Some(table) = object
            .location
            .prefix_match(&table_root)
            .and_then(|mut parts| parts.next())
            .map(|part| part.as_ref().to_owned())
            .filter(|table| {
                Uuid::try_parse(table).is_ok_and(|id| id.hyphenated().to_string() == *table)
            })
        else {
            bytes.unmarked = bytes.unmarked.saturating_add(object.size);
            continue;
        };
        let marker_time = match markers.entry(table) {
            std::collections::hash_map::Entry::Occupied(entry) => *entry.get(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                let marker = layout.table_write_marker(entry.key());
                let time = match layout.store().head(&marker).await {
                    Ok(marker) => Some(SystemTime::from(marker.last_modified)),
                    Err(StorageError::NotFound { .. }) => None,
                    Err(error) => return Err(error.into()),
                };
                *entry.insert(time)
            }
        };
        let Some(time) = marker_time else {
            bytes.unmarked = bytes.unmarked.saturating_add(object.size);
            continue;
        };
        if time >= cutoff {
            bytes.active_writer = bytes.active_writer.saturating_add(object.size);
            continue;
        }
        if aged.len() == WALK_LIMIT {
            return Err(corrupt(&table_root, "Iceberg GC candidate limit exceeded"));
        }
        aged_bytes = aged_bytes.saturating_add(object.size);
        if aged.insert(object.location.clone(), object).is_some() {
            return Err(corrupt(&table_root, "Repeated Iceberg GC candidate"));
        }
    }
    // Promotion stages never appear in Iceberg locations. The same repository
    // writer lease covers promotion, so its abandoned bodies need only age.
    let private = layout.table_upload_prefix();
    let mut staging = Vec::new();
    let mut objects = layout.store().list_stream(&private);
    while let Some(object) = objects.try_next().await? {
        check_cancelled(cancel)?;
        if SystemTime::from(object.last_modified) < cutoff {
            if aged.len() + staging.len() == WALK_LIMIT {
                return Err(corrupt(&private, "Iceberg GC candidate limit exceeded"));
            }
            bytes.aged_staging = bytes.aged_staging.saturating_add(object.size);
            staging.push(object);
        } else {
            bytes.recent = bytes.recent.saturating_add(object.size);
        }
    }
    if aged.is_empty() {
        return Ok(Inventory {
            objects: staging,
            bytes: Some(bytes),
        });
    }
    let mut reachability = Reachability {
        layout,
        bucket: format!("s3://{}--tables/", id.simple()),
        cancel,
        pointers: HashSet::new(),
        metadata: HashSet::new(),
        avro: HashSet::new(),
        unreferenced: aged,
    };
    let historical = if let Some(history) = view.root().root().history() {
        let mut roots = HashMap::new();
        for segment in load_history_chain(
            layout,
            history,
            MAX_HISTORY_CHAIN_SEGMENTS,
            MAX_HISTORY_CHAIN_BYTES,
        )
        .await?
        {
            for (name, target) in segment.refs() {
                let peeled = segment.peeled_refs().get(name);
                let oid = ObjectId::from_hex(peeled.unwrap_or(target).as_bytes())
                    .map_err(|error| corrupt(&identity_path, error))?;
                // A tag can legitimately point to a blob. Ref tips retained
                // by checkpoint history otherwise must resolve to a commit.
                let commit_required = peeled.is_some() || !name.starts_with("refs/tags/");
                roots
                    .entry(oid)
                    .and_modify(|required| *required |= commit_required)
                    .or_insert(commit_required);
            }
        }
        roots
    } else {
        HashMap::new()
    };
    if !view.refs().is_empty() || !historical.is_empty() {
        let repository = view
            .git_repository_from_store(
                layout.clone(),
                RepositoryIdentity::new("iceberg-gc", layout.repo_prefix().to_owned(), 1)?,
                Arc::new(RemoteGitRuntime::default()),
                RepositoryOptions::default(),
                2 * 1024 * 1024 * 1024,
                cancel,
                None,
            )
            .await?;
        if repository.refs().entries.len() != view.refs().len()
            || repository.refs().entries.iter().any(|reference| {
                view.refs().get(&reference.name) != Some(&reference.target.to_string())
            })
        {
            return Err(corrupt(
                &identity_path,
                "captured Git refs differ from the sweep roots",
            ));
        }
        let operation = repository.operation(OperationKind::History, cancel).await?;
        let mark = async {
            let mut pending = Vec::new();
            for (oid, commit_required) in historical {
                match operation.read_object_metadata(oid).await?.kind {
                    gix_object::Kind::Commit => pending.push(oid),
                    gix_object::Kind::Blob | gix_object::Kind::Tree if !commit_required => {}
                    _ => {
                        return Err(corrupt(
                            oid,
                            "historical Iceberg ref does not resolve to a commit",
                        ));
                    }
                }
            }
            reachability.git(&repository, &operation, pending).await
        }
        .await;
        let close = operation.finish(Ok(())).await;
        mark?;
        close?;
    }
    bytes.orphan = reachability
        .unreferenced
        .values()
        .fold(0u64, |total, object| total.saturating_add(object.size));
    bytes.history = aged_bytes.saturating_sub(bytes.orphan);
    tracing::info!(
        orphan_bytes = bytes.orphan,
        history_pinned_bytes = bytes.history,
        "Inventoried aged objects in inactive Iceberg tables"
    );
    staging.extend(reachability.unreferenced.into_values());
    Ok(Inventory {
        objects: staging,
        bytes: Some(bytes),
    })
}
