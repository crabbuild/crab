//! Catalog changes, each published as one Git commit on the catalog's branch.
//!
//! A change reads the branch head, writes any new metadata files to table
//! storage, and publishes its marker and pointer edits through native
//! publication, so every policy that applies to a push applies to it. When
//! another writer moves the branch first, the change is rebuilt on the new
//! head, and a metadata file prepared for a table that did not move is
//! reused. A turn per branch keeps this process's catalog commits from racing
//! each other.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use crab_coordination::{GcFenceHeartbeat, GcFenceLease};
use crab_remote::objects::{TreeEdits, object_id};
use crab_remote_git::{OperationKind, Revision};
use gix_hash::ObjectId;
use gix_object::Kind;
use uuid::Uuid;

use super::{
    Catalog, Failure, Reader,
    error::CatalogError,
    file_name, git_path,
    metadata::{self, Builder, CreateTable, Requirement, TableMetadata, Update},
    names::{Namespace, TableName},
    service_failure,
    tree::{self, Marker, Pointer},
    views, write_metadata,
};
use crate::{
    auth::Identity,
    cells::repository::iceberg_maintenance::{Counts, Target},
    git::{
        objects::commit_bytes,
        receive::{self, ReceiveError},
    },
};

// A change rebuilds on the new head when another writer moved the branch.
const PUBLISH_ATTEMPTS: usize = 4;

/// One catalog change.
pub(super) enum Change {
    CreateNamespace {
        namespace: Namespace,
        properties: BTreeMap<String, String>,
    },
    UpdateNamespace {
        namespace: Namespace,
        removals: Vec<String>,
        updates: BTreeMap<String, String>,
    },
    DropNamespace(Namespace),
    CreateTable {
        table: TableName,
        request: Box<CreateTable>,
    },
    Register {
        table: TableName,
        pointer: Pointer,
    },
    /// Table commits that land together: one, or a transaction's.
    Commit(Vec<TableCommit>),
    Transaction(Vec<TableCommit>),
    Maintain {
        retention: Option<crate::cells::repository::iceberg_maintenance::IcebergRetention>,
        compact: bool,
        compact_turn: u32,
        target: Option<Target>,
        as_of_ms: i64,
    },
    Evolve {
        table: TableName,
        patches: Vec<metadata::evolution::Patch>,
    },
    Restore {
        table: TableName,
        snapshot: i64,
    },
    DropTable(TableName),
    Rename {
        source: TableName,
        destination: TableName,
    },
    View(views::Change),
}

pub(super) struct TableCommit {
    pub(super) table: TableName,
    pub(super) requirements: Vec<Requirement>,
    pub(super) updates: Vec<Update>,
}

/// A successful single-table publication witnessed by this branch's queue.
#[derive(Debug)]
pub(super) struct Published {
    started: Instant,
    table: TableName,
    snapshot: Option<i64>,
}

impl Published {
    fn conflicts(&self, queued: Instant, change: &Change) -> bool {
        // Only an overlapping publication proves a conflict. A later caller
        // could be looking at a Git reset, even while this queue is busy.
        if queued >= self.started {
            return false;
        }
        let Change::Commit(commits) = change else {
            return false;
        };
        let [commit] = commits.as_slice() else {
            return false;
        };
        self.table == commit.table
            && commit.requirements.iter().any(|requirement| {
                matches!(requirement, Requirement::AssertRefSnapshotId { reference, snapshot_id }
                if reference == "main" && *snapshot_id != self.snapshot)
            })
    }
}

/// A table at one metadata file.
#[derive(Clone, serde::Deserialize, serde::Serialize)]
pub(super) struct Loaded {
    pub(super) location: String,
    pub(super) metadata: TableMetadata,
}

/// What a published change produced.
#[derive(serde::Deserialize, serde::Serialize)]
pub(super) enum Outcome {
    Namespace(BTreeMap<String, String>),
    Properties {
        updated: Vec<String>,
        removed: Vec<String>,
        missing: Vec<String>,
    },
    Tables(Vec<Loaded>),
    Staged(Box<TableMetadata>),
    Expired(u64),
    Maintained(Counts),
    View(Box<views::Loaded>),
    Done,
}

/// What a commit did to one table, for the Git commit message.
#[derive(Clone)]
enum Action {
    Created,
    /// Added snapshots, by their operation.
    Snapshots(Vec<String>),
    Updated,
    Unchanged,
}

// Keep only the latest attempt per table. Reuse its immutable metadata
// after unrelated branch movement only if the base pointer still matches.
type Prepared = BTreeMap<TableName, TableEdit>;

fn compaction_target(name: &TableName, table: Uuid) -> Target {
    Target {
        table,
        namespace: name.namespace.levels().to_vec(),
        name: name.name.clone(),
    }
}

struct TableEdit {
    previous: Option<String>,
    loaded: Loaded,
    action: Action,
    uploaded: bool,
}

/// A change's edits to the head's tree.
#[derive(Default)]
pub(super) struct Edit {
    edits: TreeEdits,
    objects: Vec<(Kind, Vec<u8>)>,
    changed: bool,
}

impl Edit {
    pub(super) fn put(&mut self, path: &str, bytes: Vec<u8>) -> Result<(), Failure> {
        let oid = object_id(Kind::Blob, &bytes).map_err(crab_remote::objects::Error::from)?;
        self.edits.insert(
            &git_path(path)?,
            Some((gix_object::tree::EntryKind::Blob.into(), oid)),
        )?;
        self.objects.push((Kind::Blob, bytes));
        self.changed = true;
        Ok(())
    }

    pub(super) fn remove(&mut self, path: &str) -> Result<(), Failure> {
        self.edits.insert(&git_path(path)?, None)?;
        self.changed = true;
        Ok(())
    }
}

/// A commit on `head` and the objects it adds.
pub(super) struct NewCommit {
    pub(super) head: ObjectId,
    pub(super) id: ObjectId,
    pub(super) objects: Vec<(Kind, Vec<u8>)>,
}

/// A change's outcome, and its commit unless the change edits nothing.
pub(super) struct Built {
    pub(super) commit: Option<NewCommit>,
    pub(super) outcome: Outcome,
}

// Publication includes dependency verification inside Git receive. Keep
// these timings separate so nested durations are never added together.
pub(super) async fn timed<T, E>(
    repository: Uuid,
    phase: &'static str,
    work: impl Future<Output = Result<T, E>>,
) -> Result<T, E> {
    let start = std::time::Instant::now();
    let result = work.await;
    tracing::debug!(%repository, phase, elapsed_us = start.elapsed().as_micros(), success = result.is_ok(), "Iceberg publication timing");
    result
}

impl Catalog {
    /// Publishes `change` as one commit on the catalog's branch.
    pub(super) async fn publish(
        &self,
        change: Change,
        replay: Option<super::replay::Key>,
    ) -> Result<Outcome, CatalogError> {
        self.publish_with_head(change, replay, None).await
    }

    pub(super) async fn publish_at(
        &self,
        change: Change,
        replay: super::replay::Key,
        expected: ObjectId,
    ) -> Result<Outcome, CatalogError> {
        self.publish_with_head(change, Some(replay), Some(expected))
            .await
    }

    async fn publish_with_head(
        &self,
        change: Change,
        replay: Option<super::replay::Key>,
        expected: Option<ObjectId>,
    ) -> Result<Outcome, CatalogError> {
        let branch = self.branch()?.to_owned();
        let actor = crate::app::actor(&self.principal).map_err(|_| {
            CatalogError::Forbidden("Use an account to publish table changes".to_owned())
        })?;
        let repo = self.repository.id;
        // Read-scoped requests must never queue behind a writer.
        super::require_write_grant(&self.principal, repo)?;
        let queued = Instant::now();
        let mut turn = timed(
            repo,
            "branch_wait",
            self.server.iceberg.turn(repo, &branch, replay.is_some()),
        )
        .await?;
        let principal = self.current_writer().await?;
        if matches!(change, Change::Maintain { .. })
            && principal.write_role(repo) != Some(crate::RepositoryAccess::Admin)
        {
            return Err(CatalogError::Forbidden(
                "The scheduling account needs current administrator access".into(),
            ));
        }
        // A keyed retry must resolve its receipt even if its original
        // snapshot is now stale. The queue can only reject, never approve.
        if replay.is_none() && turn.as_ref().is_some_and(|p| p.conflicts(queued, &change)) {
            self.audit("catalog_change", None, false);
            return Err(CatalogError::CommitFailed(
                "Concurrent commit changed the main snapshot. Reload the table and retry".into(),
            ));
        }
        let lease = GcFenceLease::acquire_writer(
            self.repository.store.inner(),
            self.repository.layout.repo_prefix(),
            Duration::from_secs(90),
        )
        .await
        .map_err(|error| {
            tracing::debug!(%error, "Table publication admission deferred");
            CatalogError::Unavailable("Table storage is busy".into())
        })?;
        let cancelled = self.server.cancellation.child_token();
        let heartbeat = GcFenceHeartbeat::spawn(&lease, cancelled.clone(), Duration::from_secs(30));
        let mut prepared = Prepared::default();
        let result = tokio::select! {
            biased;
            () = cancelled.cancelled() => Err(CatalogError::StateUnknown(
                "Table publication admission ended; check the branch before retrying".into(),
            )),
            result = self.publish_admitted(&change, replay, expected, branch, &actor, &mut turn, &mut prepared) => result,
        };
        heartbeat.stop().await;
        if let Err(error) = lease.release().await {
            tracing::warn!(%error, "Table publication admission release failed");
        }
        drop(turn);
        // Publication has settled. Notification failures cannot turn a
        // successful commit into a failed client response. The daily walk
        // also discovers direct Git changes and missed notifications.
        if result.is_ok() && matches!(change, Change::Commit(_) | Change::Transaction(_)) {
            let targets = prepared
                .into_iter()
                .filter(|(_, edit)| matches!(edit.action, Action::Snapshots(_)))
                .map(|(name, edit)| compaction_target(&name, edit.loaded.metadata.table_uuid))
                .collect();
            if let Err(error) = super::maintenance::schedule(self, targets).await {
                tracing::warn!(repository = %repo, %error, "Iceberg compaction notification deferred");
            }
        }
        let operation = match change {
            Change::Maintain { .. } => "maintenance",
            Change::Restore { .. } => "restore_snapshot",
            Change::Evolve { .. } => "evolve_schema",
            Change::Transaction(_) => "transaction",
            _ => "catalog_change",
        };
        let table = match &result {
            Ok(Outcome::Tables(tables)) if tables.len() == 1 => Some(tables[0].metadata.table_uuid),
            Ok(Outcome::Staged(metadata)) => Some(metadata.table_uuid),
            _ => None,
        };
        self.audit(operation, table, result.is_ok());
        result
    }

    async fn publish_admitted(
        &self,
        change: &Change,
        replay: Option<super::replay::Key>,
        expected: Option<ObjectId>,
        branch: String,
        actor: &Identity,
        published: &mut Option<Published>,
        prepared: &mut Prepared,
    ) -> Result<Outcome, CatalogError> {
        let key = (
            self.repository.config.owner.clone(),
            self.repository.config.name.clone(),
        );
        if let Some(replay) = replay {
            return self
                .publish_replayable(
                    replay,
                    &branch,
                    actor,
                    self.build(&branch, expected, change, actor, prepared),
                )
                .await;
        }
        let mut attempt = 0;
        loop {
            attempt += 1;
            let built = self
                .build(&branch, expected, change, actor, prepared)
                .await
                .map_err(unpublished)?;
            let Some(NewCommit { head, id, objects }) = built.commit else {
                return Ok(built.outcome);
            };
            let update = crab_git::receive_plan::RefUpdate {
                name: branch.clone(),
                old: Some(head),
                new: Some(id),
            };
            let started = Instant::now();
            let publish = receive::publish_objects(
                Arc::clone(&self.server),
                self.principal.clone(),
                key.clone(),
                update,
                objects,
                None,
                None,
            );
            match timed(self.repository.id, "publish", publish).await {
                Ok(()) => {
                    if let (Change::Commit(commits), Outcome::Tables(tables)) =
                        (change, &built.outcome)
                        && let ([commit], [table]) = (commits.as_slice(), tables.as_slice())
                    {
                        *published = Some(Published {
                            started,
                            table: commit.table.clone(),
                            snapshot: table.metadata.refs.get("main").map(|r| r.snapshot_id),
                        });
                    }
                    return Ok(built.outcome);
                }
                Err(error) if error.branch_moved() && attempt < PUBLISH_ATTEMPTS => continue,
                Err(error) => return Err(publication_failure(&error)),
            }
        }
    }

    pub(super) async fn preview_edit(
        &self,
        change: &Change,
        expected: ObjectId,
    ) -> Result<i32, CatalogError> {
        let (Change::Evolve { table, .. } | Change::Restore { table, .. }) = change else {
            return Err(CatalogError::BadRequest(
                "Choose a schema edit or snapshot to preview".into(),
            ));
        };
        self.branch()?;
        self.current_writer().await?;
        let reader = self.read().await?;
        let result = async {
            if reader.snapshot.commit_oid() != expected {
                return Err(CatalogError::CommitFailed(
                    "The branch changed. Refresh Tables and review again.".into(),
                )
                .into());
            }
            let now = crate::cells::unix_now_ms()
                .map_err(|error| super::app_failure(crate::app::Error::Cell(error)))?;
            let mut prepared = Prepared::default();
            // These edits only build metadata in memory. Upload and Git
            // publication belong to build(), after a fresh expected-head check.
            self.edit(&reader, change, &mut prepared, now).await?;
            let edit = prepared
                .get(table)
                .ok_or_else(|| CatalogError::BadRequest("No changes to publish".into()))?;
            Ok(edit.loaded.metadata.current_schema_id)
        }
        .await;
        let schema = reader.finish(result).await?;
        self.current_writer().await?;
        Ok(schema)
    }

    /// Builds the change on the branch's current head.
    async fn build(
        &self,
        branch: &str,
        expected: Option<ObjectId>,
        change: &Change,
        actor: &Identity,
        prepared: &mut Prepared,
    ) -> Result<Built, CatalogError> {
        let cancellation = self.server.cancellation.child_token();
        let git = self
            .repository
            .open_current(&self.server, self.server.options, &cancellation)
            .await
            .map_err(service_failure)?;
        let head = git
            .refs()
            .entries
            .iter()
            .find(|reference| reference.name == branch)
            .map(|reference| reference.target)
            .ok_or_else(|| {
                CatalogError::NotFound(format!(
                    "Branch {} does not exist; create it with Git first",
                    branch.trim_start_matches("refs/heads/")
                ))
            })?;
        if expected.is_some_and(|expected| expected != head) {
            return Err(CatalogError::CommitFailed(
                "The branch changed. Refresh Tables and review your changes before retrying."
                    .into(),
            ));
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| CatalogError::Internal("The server clock is invalid".to_owned()))?;
        let now_ms = i64::try_from(now.as_millis())
            .map_err(|_| CatalogError::Internal("The server clock is invalid".to_owned()))?;
        let reader = Reader::open(
            git,
            OperationKind::Repository,
            &Revision::Commit(head),
            self.repository.id,
            cancellation,
        )
        .await?;
        let built = async {
            let (edit, outcome, message) = self.edit(&reader, change, prepared, now_ms).await?;
            // Finish every table's requirements and updates first. A conflict
            // on the last table must not leave uploads for the earlier ones.
            for table in prepared.values_mut().filter(|table| !table.uploaded) {
                let loaded = &table.loaded;
                write_metadata(&self.repository, &loaded.location, &loaded.metadata).await?;
                table.uploaded = true;
            }
            let commit = commit(&reader, head, edit, actor, &message, now.as_secs()).await?;
            Ok(Built { commit, outcome })
        }
        .await;
        reader.finish(built).await
    }

    /// The edits `change` makes to the head `reader` pins, what it
    /// produced, and its commit message.
    async fn edit(
        &self,
        reader: &Reader,
        change: &Change,
        prepared: &mut Prepared,
        now_ms: i64,
    ) -> Result<(Edit, Outcome, String), Failure> {
        let mut edit = Edit::default();
        match change {
            Change::View(change) => self.edit_view(reader, change, now_ms).await,
            Change::CreateNamespace {
                namespace,
                properties,
            } => {
                if let Some(parent) = namespace.parent() {
                    reader.namespace(&parent).await?;
                }
                if reader.marker(namespace).await?.is_some() {
                    return Err(CatalogError::AlreadyExists(format!(
                        "Namespace already exists: {namespace}"
                    ))
                    .into());
                }
                edit.put(
                    &tree::marker_path(namespace),
                    Marker::new(properties.clone()).to_bytes()?,
                )?;
                Ok((
                    edit,
                    Outcome::Namespace(properties.clone()),
                    format!("Create Iceberg namespace {namespace}"),
                ))
            }
            Change::UpdateNamespace {
                namespace,
                removals,
                updates,
            } => {
                let marker = reader.namespace(namespace).await?;
                if let Some(key) = removals.iter().find(|key| updates.contains_key(*key)) {
                    return Err(CatalogError::BadRequest(format!(
                        "Property {key} is both updated and removed"
                    ))
                    .into());
                }
                let (removed, missing): (Vec<_>, Vec<_>) = removals
                    .iter()
                    .cloned()
                    .partition(|key| marker.properties.contains_key(key));
                let mut properties = marker.properties.clone();
                for key in &removed {
                    properties.remove(key);
                }
                properties.extend(updates.clone());
                if properties != marker.properties {
                    edit.put(
                        &tree::marker_path(namespace),
                        Marker::new(properties).to_bytes()?,
                    )?;
                }
                Ok((
                    edit,
                    Outcome::Properties {
                        updated: updates.keys().cloned().collect(),
                        removed,
                        missing,
                    },
                    format!("Update Iceberg namespace {namespace} properties"),
                ))
            }
            Change::DropNamespace(namespace) => {
                reader.namespace(namespace).await?;
                let entries = reader.entries(&tree::namespace_folder(namespace)).await?;
                if entries.iter().any(|entry| file_name(entry) != tree::MARKER) {
                    return Err(CatalogError::NamespaceNotEmpty(format!(
                        "Namespace {namespace} still holds tables, views, or namespaces"
                    ))
                    .into());
                }
                edit.remove(&tree::marker_path(namespace))?;
                Ok((
                    edit,
                    Outcome::Done,
                    format!("Drop Iceberg namespace {namespace}"),
                ))
            }
            Change::CreateTable { table, request } => {
                reader.vacant_name(table).await?;
                let path = tree::pointer_path(table);
                let loaded = match prepared.get(table) {
                    Some(edit) => edit.loaded.clone(),
                    None => {
                        let id = Uuid::now_v7();
                        let metadata =
                            TableMetadata::create(self.repository.id, id, request, now_ms)?;
                        let location = tree::next_metadata_location(self.repository.id, id, None);
                        let loaded = Loaded { location, metadata };
                        prepared.insert(
                            table.clone(),
                            TableEdit {
                                previous: None,
                                loaded: loaded.clone(),
                                action: Action::Created,
                                uploaded: false,
                            },
                        );
                        loaded
                    }
                };
                edit.put(
                    &path,
                    Pointer::new(loaded.metadata.table_uuid, loaded.location.clone()).to_bytes()?,
                )?;
                Ok((
                    edit,
                    Outcome::Tables(vec![loaded]),
                    format!("Create Iceberg table {table}"),
                ))
            }
            Change::Register { table, pointer } => {
                reader.vacant_name(table).await?;
                let path = tree::pointer_path(table);
                let metadata = self.metadata(pointer).await?;
                // Native receive checks the full immutable file closure before publishing.
                edit.put(&path, pointer.to_bytes()?)?;
                let loaded = Loaded {
                    location: pointer.metadata_location.clone(),
                    metadata,
                };
                Ok((
                    edit,
                    Outcome::Tables(vec![loaded]),
                    format!("Register Iceberg table {table}"),
                ))
            }
            Change::Commit(commits) | Change::Transaction(commits) => {
                let mut seen = BTreeSet::new();
                let mut tables = Vec::new();
                let mut actions = Vec::with_capacity(commits.len());
                for commit in commits {
                    if !seen.insert(&commit.table) {
                        return Err(CatalogError::BadRequest(format!(
                            "A transaction names table {} twice",
                            commit.table
                        ))
                        .into());
                    }
                    let (loaded, action) = self
                        .commit_table(reader, commit, prepared, now_ms, &mut edit)
                        .await?;
                    if matches!(change, Change::Commit(_)) {
                        tables.push(loaded);
                    }
                    actions.push((&commit.table, action));
                }
                let outcome = if matches!(change, Change::Transaction(_)) {
                    Outcome::Done
                } else {
                    Outcome::Tables(tables)
                };
                Ok((edit, outcome, commit_message(&actions)))
            }
            Change::Maintain {
                retention,
                compact,
                compact_turn,
                target,
                as_of_ms,
            } => {
                let mut expired = 0_u64;
                let mut compacted = 0_u64;
                let mut stats = None;
                let mut follow_up = None;
                let index = super::manifest_cache::Index::open(if *compact {
                    self.server.iceberg.cache.as_deref()
                } else {
                    None
                })
                .await;
                let tables = match target {
                    Some(job) => {
                        let namespace = Namespace::new(job.namespace.clone())?;
                        vec![TableName::new(namespace, &job.name)?]
                    }
                    None => super::maintenance::tables(reader, *compact_turn).await?,
                };
                for table in tables {
                    if retention.is_none() && compacted > 0 {
                        break;
                    }
                    // A queued name can be dropped or reused before it is due.
                    // Read only the original table, against the current branch.
                    let pointer = if let Some(job) = target {
                        let Some(pointer) = reader
                            .pointer(&table)
                            .await?
                            .filter(|p| p.table_uuid == job.table)
                        else {
                            continue;
                        };
                        pointer
                    } else {
                        reader.table(&table).await?
                    };
                    let metadata = self.metadata(&pointer).await?;
                    let mut updates = Vec::new();
                    if let Some(retention) = retention {
                        let snapshot_ids =
                            super::maintenance::expire(&metadata, *retention, *as_of_ms)?;
                        expired += snapshot_ids.len() as u64;
                        if !snapshot_ids.is_empty() {
                            updates.push(Update::RemoveSnapshots { snapshot_ids });
                        }
                    }
                    if *compact
                        && compacted == 0
                        && let Some(rewrite) = super::maintenance::compact::updates(
                            &index,
                            &self.repository,
                            &metadata,
                            now_ms,
                        )
                        .await?
                    {
                        if rewrite.backlog {
                            follow_up = Some(compaction_target(&table, metadata.table_uuid));
                        }
                        updates.extend(rewrite.updates);
                        compacted = rewrite.inputs;
                        stats = Some(rewrite.stats);
                    }
                    if updates.is_empty() {
                        continue;
                    }
                    self.commit_table(
                        reader,
                        &TableCommit {
                            table,
                            requirements: Vec::new(),
                            updates,
                        },
                        prepared,
                        now_ms,
                        &mut edit,
                    )
                    .await?;
                }
                let outcome = Outcome::Maintained(Counts {
                    follow_up,
                    expired_snapshots: retention.map(|_| expired),
                    compacted_files: compact.then_some(compacted),
                    rewrite: stats,
                });
                let message = if *compact {
                    "Maintain Iceberg tables"
                } else {
                    "Expire Iceberg snapshots"
                };
                Ok((edit, outcome, message.into()))
            }
            Change::Evolve { table, patches } => {
                let pointer = reader.table(table).await?;
                let base = self.metadata(&pointer).await?;
                let request = TableCommit {
                    table: table.clone(),
                    requirements: Vec::new(),
                    updates: metadata::evolution::updates(&base, patches)?,
                };
                let builder = Builder::new(base.clone(), self.repository.id, now_ms);
                let previous = Loaded {
                    location: pointer.metadata_location,
                    metadata: base,
                };
                self.prepare_table(builder, Some(previous), &request, prepared, &mut edit)?;
                Ok((
                    edit,
                    Outcome::Done,
                    format!("Evolve Iceberg schema for {table}"),
                ))
            }
            Change::Restore { table, snapshot } => {
                let pointer = reader.table(table).await?;
                let base = self.metadata(&pointer).await?;
                if base.current_snapshot_id == Some(*snapshot) {
                    return Err(
                        CatalogError::BadRequest("Snapshot is already current".into()).into(),
                    );
                }
                // Restore only the data head. The current schema, named refs,
                // branch retention policy and monotonic row allocator survive.
                let policy = base.refs.get("main");
                let request = TableCommit {
                    table: table.clone(),
                    requirements: Vec::new(),
                    updates: vec![Update::SetSnapshotRef {
                        ref_name: "main".into(),
                        kind: metadata::RefKind::Branch,
                        snapshot_id: *snapshot,
                        min_snapshots_to_keep: policy.and_then(|v| v.min_snapshots_to_keep),
                        max_snapshot_age_ms: policy.and_then(|v| v.max_snapshot_age_ms),
                        max_ref_age_ms: policy.and_then(|v| v.max_ref_age_ms),
                    }],
                };
                let builder = Builder::new(base.clone(), self.repository.id, now_ms);
                let previous = Loaded {
                    location: pointer.metadata_location,
                    metadata: base,
                };
                self.prepare_table(builder, Some(previous), &request, prepared, &mut edit)?;
                Ok((
                    edit,
                    Outcome::Done,
                    format!("Restore Iceberg table {table} to snapshot {snapshot}"),
                ))
            }
            Change::DropTable(table) => {
                let path = tree::pointer_path(table);
                if reader.file(&path).await?.is_none() {
                    return Err(CatalogError::NoSuchTable(format!(
                        "Table does not exist: {table}"
                    ))
                    .into());
                }
                edit.remove(&path)?;
                Ok((edit, Outcome::Done, format!("Drop Iceberg table {table}")))
            }
            Change::Rename {
                source,
                destination,
            } => {
                let source_path = tree::pointer_path(source);
                let pointer = reader.file(&source_path).await?.ok_or_else(|| {
                    CatalogError::NoSuchTable(format!("Table does not exist: {source}"))
                })?;
                reader.vacant_name(destination).await?;
                let destination_path = tree::pointer_path(destination);
                edit.remove(&source_path)?;
                edit.put(&destination_path, pointer.to_vec())?;
                Ok((
                    edit,
                    Outcome::Done,
                    format!("Rename Iceberg table {source} to {destination}"),
                ))
            }
        }
    }

    /// Applies one table's commit, adding its pointer edit to `edit`.
    async fn commit_table(
        &self,
        reader: &Reader,
        commit: &TableCommit,
        prepared: &mut Prepared,
        now_ms: i64,
        edit: &mut Edit,
    ) -> Result<(Loaded, Action), Failure> {
        let repository = self.repository.id;
        let table = &commit.table;
        let (builder, previous) = match reader.pointer(table).await? {
            Some(pointer) => {
                let base = self.metadata(&pointer).await?;
                for requirement in &commit.requirements {
                    metadata::check(Some(&base), requirement)?;
                }
                let current = Loaded {
                    location: pointer.metadata_location,
                    metadata: base,
                };
                (
                    Builder::new(current.metadata.clone(), repository, now_ms),
                    Some(current),
                )
            }
            None => {
                // Only a staged create's commit may name a table that does
                // not exist yet.
                if !commit
                    .requirements
                    .iter()
                    .any(|requirement| matches!(requirement, Requirement::AssertCreate))
                {
                    return Err(CatalogError::NoSuchTable(format!(
                        "Table does not exist: {table}"
                    ))
                    .into());
                }
                for requirement in &commit.requirements {
                    metadata::check(None, requirement)?;
                }
                reader.vacant_name(table).await?;
                let id = commit
                    .updates
                    .iter()
                    .find_map(|update| match update {
                        Update::AssignUuid { uuid } => Some(*uuid),
                        _ => None,
                    })
                    .unwrap_or_else(Uuid::now_v7);
                (
                    Builder::empty(repository, id, tree::table_location(repository, id), now_ms),
                    None,
                )
            }
        };
        self.prepare_table(builder, previous, commit, prepared, edit)
    }

    fn prepare_table(
        &self,
        builder: Builder,
        previous: Option<Loaded>,
        commit: &TableCommit,
        prepared: &mut Prepared,
        edit: &mut Edit,
    ) -> Result<(Loaded, Action), Failure> {
        let repository = self.repository.id;
        let table = &commit.table;
        let path = tree::pointer_path(table);
        let base = previous.as_ref().map(|current| current.location.clone());
        if let Some(saved) = prepared.get(table).filter(|saved| saved.previous == base) {
            let (loaded, action) = (saved.loaded.clone(), saved.action.clone());
            edit.put(
                &path,
                Pointer::new(loaded.metadata.table_uuid, loaded.location.clone()).to_bytes()?,
            )?;
            return Ok((loaded, action));
        }
        let mut builder = builder;
        for update in &commit.updates {
            builder.apply(update.clone())?;
        }
        let Some(built) = builder.finish()? else {
            // Updates that restate the table leave it at its metadata file.
            let current = previous.ok_or_else(|| {
                CatalogError::BadRequest(format!("The commit does not create table {table}"))
            })?;
            return Ok((current, Action::Unchanged));
        };
        let mut metadata = built.metadata;
        let location = match &previous {
            Some(current) => {
                metadata
                    .record_previous(current.location.clone(), current.metadata.last_updated_ms);
                tree::next_metadata_location(
                    repository,
                    metadata.table_uuid,
                    Some(&current.location),
                )
            }
            None => tree::next_metadata_location(repository, metadata.table_uuid, None),
        };
        let action = match (&previous, built.added.as_slice()) {
            (None, _) => Action::Created,
            (Some(_), []) => Action::Updated,
            (Some(_), added) => Action::Snapshots(
                added
                    .iter()
                    .map(|snapshot| snapshot.operation().to_owned())
                    .collect(),
            ),
        };
        let loaded = Loaded { location, metadata };
        prepared.insert(
            table.clone(),
            TableEdit {
                previous: base,
                loaded: loaded.clone(),
                action: action.clone(),
                uploaded: false,
            },
        );
        edit.put(
            &path,
            Pointer::new(loaded.metadata.table_uuid, loaded.location.clone()).to_bytes()?,
        )?;
        Ok((loaded, action))
    }
}

/// Builds the commit applying `edit` to `head`, or `None` when its tree is
/// unchanged.
async fn commit(
    reader: &Reader,
    head: ObjectId,
    edit: Edit,
    actor: &Identity,
    message: &str,
    seconds: u64,
) -> Result<Option<NewCommit>, Failure> {
    if !edit.changed {
        return Ok(None);
    }
    let base = reader.snapshot.root_tree_oid();
    let mut objects = edit.objects;
    let root = edit
        .edits
        .apply(&reader.operation, base, &mut objects)
        .await?;
    if root == base {
        return Ok(None);
    }
    let commit = commit_bytes(root, &[head], actor, message, seconds)?;
    let id = object_id(Kind::Commit, &commit).map_err(crab_remote::objects::Error::from)?;
    objects.push((Kind::Commit, commit));
    Ok(Some(NewCommit { head, id, objects }))
}

fn commit_message(actions: &[(&TableName, Action)]) -> String {
    let [(table, action)] = actions else {
        return format!("Commit {} Iceberg tables", actions.len());
    };
    match action {
        Action::Created => format!("Create Iceberg table {table}"),
        Action::Snapshots(operations) => {
            let operation = match operations.as_slice() {
                [operation] => operation.as_str(),
                _ => "commit",
            };
            let verb = match operation {
                "append" => "Append to",
                "overwrite" => "Overwrite",
                "delete" => "Delete from",
                "replace" => "Rewrite files of",
                _ => "Commit snapshots to",
            };
            format!("{verb} Iceberg table {table}")
        }
        Action::Updated | Action::Unchanged => format!("Update Iceberg table {table}"),
    }
}

/// A failure before publication. The commit certainly did not land, so a
/// client may reload and retry instead of treating its state as unknown.
fn unpublished(error: CatalogError) -> CatalogError {
    match error {
        CatalogError::Unavailable(message)
        | CatalogError::Internal(message)
        | CatalogError::StateUnknown(message) => CatalogError::CommitFailed(message),
        error => error,
    }
}

/// The catalog's answer to a refused or failed publication. Refusals
/// published nothing; any other failure leaves the commit's state unknown.
pub(super) fn publication_failure(error: &ReceiveError) -> CatalogError {
    use crab_git::receive_plan::ReceivePlanError;
    let refused = |message: &str| CatalogError::Forbidden(message.to_owned());
    match error {
        ReceiveError::Forbidden | ReceiveError::NotFound => refused("Write access is required"),
        ReceiveError::Protected => {
            refused("This branch is protected; change it through a pull request")
        }
        ReceiveError::Archived => refused("This repository is archived and read-only"),
        ReceiveError::Locked => refused("A path in this commit is locked by another user"),
        ReceiveError::RefRule(message) => refused(message),
        ReceiveError::Graph(ReceivePlanError::Subtree { source }) => {
            match source.downcast_ref::<CatalogError>() {
                Some(error) if !error.replayable() => {
                    CatalogError::Unavailable("Table storage is temporarily unavailable".into())
                }
                _ => CatalogError::BadRequest(source.to_string()),
            }
        }
        ReceiveError::Graph(ReceivePlanError::Namespace(_))
        | ReceiveError::Write(crab_write::WriteError::Namespace(_)) => {
            CatalogError::BadRequest("The branch name conflicts with another branch".to_owned())
        }
        ReceiveError::TooLarge => CatalogError::BadRequest("The commit is too large".to_owned()),
        ReceiveError::Busy | ReceiveError::Staging(crate::local_disk::Error::Busy(_)) => {
            CatalogError::Unavailable("Git writes are busy; retry shortly".to_owned())
        }
        ReceiveError::ActionsQueueFull => {
            CatalogError::Unavailable(receive::ACTIONS_QUEUE_FULL.to_owned())
        }
        ReceiveError::Coordination(
            crab_coordination::CoordinationError::PushLockHeld { .. }
            | crab_coordination::CoordinationError::GcFenceHeld { .. },
        ) => CatalogError::Unavailable("Git publication is recovering; retry shortly".into()),
        error if error.branch_moved() => CatalogError::CommitFailed(
            "Concurrent writes kept moving the branch; reload the table and retry".to_owned(),
        ),
        _ => {
            tracing::error!(error = ?error, "Iceberg catalog publication failed");
            CatalogError::StateUnknown(
                "The commit may or may not have been published; reload the table".to_owned(),
            )
        }
    }
}
