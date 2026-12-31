//! Keeps the refs of the current Git source in the repository Cell.

use std::time::Instant;

use crate::cells::MutationIdentity;
use crate::cells::{CellClient, Committed};
use crab_metadata::manifest_store::RepositorySnapshot;
use crab_storage::{Store, StoreLayout};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::cells::repository::projection;

const REF_BATCH: usize = 128;

/// Make the current source the ready epoch after Git generation maintenance.
pub(crate) async fn reconcile(
    layout: &StoreLayout<Store>,
    context: crate::repository::maintenance::ProjectionContext,
    cancellation: &CancellationToken,
) -> crate::Result<Option<projection::SourceIdentity>> {
    let Some(client) = context.client else {
        return Ok(None);
    };
    if cancellation.is_cancelled() {
        return Err(crab_remote_git::Error::Cancelled.into());
    }
    let build_started = Instant::now();
    context
        .metrics
        .record_projection_origin_read(crate::metrics::ProjectionOriginReadKind::Snapshot);
    let snapshot = open_view(layout).await?.git_snapshot()?;
    let source = source_identity(&snapshot)?;
    let cell = client.repository(context.repository_id)?;
    let target = cell.target;
    let client = cell.client.clone();
    let current = state(&client, target).await?;
    // The verified source is immutable. Reusing it is read-only; collection
    // still resumes from retired epoch rows after a process interruption.
    let result = if current.source_token.as_deref() == Some(source.source_token.as_str()) {
        Ok(Some(current.collection_pending))
    } else {
        build_epoch(
            layout,
            &client,
            &target,
            &source,
            &snapshot,
            &context.metrics,
        )
        .await
    };
    let result = match result {
        Ok(Some(pending)) => collect(&client, &target, &source, pending, cancellation)
            .await
            .map(|()| Some(source)),
        Ok(None) => Ok(None),
        Err(error) => Err(error),
    };
    let build_result = match &result {
        Ok(Some(_)) => crate::metrics::ProjectionBuildResult::Ok,
        Ok(None) => crate::metrics::ProjectionBuildResult::Superseded,
        Err(crate::Error::Remote(crab_remote_git::Error::SnapshotUnavailable)) => {
            crate::metrics::ProjectionBuildResult::Superseded
        }
        Err(_) => crate::metrics::ProjectionBuildResult::Error,
    };
    context.metrics.record_projection_build(
        crate::metrics::ProjectionPhase::Reconcile,
        build_result,
        build_started.elapsed(),
    );
    result
}

/// Reclaim retired rows in short Cell transactions.
///
/// `pending` comes from the Cell's last acknowledgement or state read, so an
/// unchanged source with nothing to reclaim writes nothing.
async fn collect(
    client: &CellClient,
    target: &Uuid,
    source: &projection::SourceIdentity,
    mut pending: bool,
    cancellation: &CancellationToken,
) -> crate::Result<()> {
    let source = serde_json::to_vec(source)?;
    while pending {
        check_cancelled(cancellation)?;
        let projection::ProjectionAck::Collected { pending: remaining } = apply_batch(
            client,
            target,
            projection::OP_COLLECT,
            0,
            &source,
            Vec::new(),
        )
        .await?
        else {
            return Err(crate::Error::Config(
                "projection collection returned an invalid acknowledgement",
            ));
        };
        pending = remaining;
    }
    Ok(())
}

/// Derive the exact source identity used by Cell epoch promotion and reads.
pub(crate) fn source_identity(
    snapshot: &RepositorySnapshot,
) -> crate::Result<projection::SourceIdentity> {
    let manifest = &snapshot.manifest;
    let mut source = projection::SourceIdentity {
        source_token: String::new(),
        manifest_generation: manifest.generation,
        manifest_etag: snapshot.manifest_etag.clone(),
        journal_state_digest: snapshot.journal.state_digest.clone(),
        pack_index_hash: manifest.pack_index_hash.clone(),
        git_validation_digest: manifest.git_validation_digest.clone(),
        commit_graph_hash: manifest.commit_graph_hash.clone(),
        path_state_hash: manifest.path_state_hash.clone(),
        head_ref: manifest.head.as_bytes().to_vec(),
    };
    let canonical = serde_json::to_vec(&source)?;
    source.source_token = blake3::hash(&canonical).to_hex().to_string();
    Ok(source)
}

pub(crate) struct CachedSource {
    verified: Instant,
    source_token: String,
}

pub(crate) async fn current_source(
    repository: &crate::repository::Repository,
    server: &crate::server::Server,
    cancellation: &CancellationToken,
) -> crate::Result<projection::SourceIdentity> {
    current_source_within(
        repository,
        server,
        crate::repository::BROWSE_PROBE_INTERVAL,
        cancellation,
    )
    .await
}

/// Validate the source of a snapshot verified within `window`, probing when it is older.
pub(crate) async fn current_source_within(
    repository: &crate::repository::Repository,
    server: &crate::server::Server,
    window: std::time::Duration,
    cancellation: &CancellationToken,
) -> crate::Result<projection::SourceIdentity> {
    let opened = repository.open_within(server, window, cancellation).await?;
    validate_source(repository, &opened.source, cancellation).await?;
    Ok(opened.source)
}

pub(crate) async fn validate_source(
    repository: &crate::repository::Repository,
    source: &projection::SourceIdentity,
    cancellation: &CancellationToken,
) -> crate::Result<()> {
    let mut cached = tokio::select! {
        biased;
        () = cancellation.cancelled() => return Err(crab_remote_git::Error::Cancelled.into()),
        cached = repository.projection_source.lock() => cached,
    };
    // Foreground attribution and background probes share proof for the captured
    // source; a second open could validate a newer snapshot than the reader.
    if cached.as_ref().is_some_and(|previous| {
        previous.source_token == source.source_token
            && previous.verified.elapsed() < crate::integrity::SCRUB_INTERVAL
    }) {
        return Ok(());
    }
    tokio::select! {
        biased;
        () = cancellation.cancelled() => return Err(crab_remote_git::Error::Cancelled.into()),
        result = async {
            if let Some(hash) = source.path_state_hash.as_deref() {
                crab_metadata::path_state::load_path_state_descriptor(
                    &repository.store,
                    &repository.layout,
                    hash,
                    crab_metadata::path_state::DEFAULT_MAX_PATH_STATE_BYTES,
                )
                .await
                .map_err(path_state_error)?;
            }
            Ok::<_, crate::Error>(())
        } => result?,
    }
    *cached = Some(CachedSource {
        verified: Instant::now(),
        source_token: source.source_token.clone(),
    });
    Ok(())
}

fn path_state_error(error: crab_metadata::error::MetadataError) -> crate::Error {
    use crab_metadata::error::MetadataError;
    match error {
        MetadataError::CorruptObject { .. }
        | MetadataError::Storage {
            source:
                crab_storage::StorageError::CorruptObject { .. }
                | crab_storage::StorageError::NotFound { .. },
        } => crab_remote_git::Error::Corrupt {
            stage: crab_remote_git::CorruptionStage::PathState,
        }
        .into(),
        error => crab_remote_git::Error::Metadata(error).into(),
    }
}

pub(crate) async fn state(
    client: &CellClient,
    repository_id: Uuid,
) -> crate::Result<projection::ProjectionStateView> {
    let cell = client.repository(repository_id)?;
    cell.client
        .query::<projection::GetProjectionState>(&cell.target, None, projection::ProjectionState)
        .await
        .map(|observed| observed.output)
        .map_err(crate::Error::Cell)
}

/// The building Cell epoch every batch of one projection build is bound to.
struct Epoch<'a> {
    client: &'a CellClient,
    target: &'a Uuid,
    source: &'a [u8],
    id: u64,
    metrics: &'a crate::metrics::Metrics,
}

impl Epoch<'_> {
    async fn apply(&self, operation: u8) -> crate::Result<projection::ProjectionAck> {
        apply_batch(
            self.client,
            self.target,
            operation,
            self.id,
            self.source,
            Vec::new(),
        )
        .await
    }

    async fn send(
        &self,
        operation: u8,
        refs: &[projection::RefRow],
    ) -> crate::Result<projection::ProjectionAck> {
        let payload = serde_json::to_vec(refs)?;
        self.metrics.record_projection_batch(
            crate::metrics::ProjectionBatchKind::Refs,
            refs.len() as u64,
            payload.len() as u64,
        );
        apply_batch(
            self.client,
            self.target,
            operation,
            self.id,
            self.source,
            payload,
        )
        .await
    }
}

/// Make `source` the ready epoch; `None` means the origin moved during the
/// import, otherwise whether retired rows remain to collect.
async fn build_epoch(
    layout: &StoreLayout<Store>,
    client: &CellClient,
    target: &Uuid,
    source: &projection::SourceIdentity,
    snapshot: &RepositorySnapshot,
    metrics: &crate::metrics::Metrics,
) -> crate::Result<Option<bool>> {
    let source_bytes = serde_json::to_vec(source)?;
    let begun = apply_batch(
        client,
        target,
        projection::OP_BEGIN,
        0,
        &source_bytes,
        Vec::new(),
    )
    .await?;
    let id = match begun {
        projection::ProjectionAck::Ready { pending } => return Ok(Some(pending)),
        projection::ProjectionAck::Building { epoch_id } => epoch_id,
        _ => {
            return Err(crate::Error::Config(
                "projection begin returned an invalid acknowledgement",
            ));
        }
    };
    let epoch = Epoch {
        client,
        target,
        source: &source_bytes,
        id,
        metrics,
    };
    let last_refs = match build_epoch_contents(&epoch, snapshot).await {
        Ok(rows) => rows,
        Err(error) => {
            let _ = epoch.apply(projection::OP_SUPERSEDE).await;
            return Err(error);
        }
    };

    let latest = open_view(layout).await?.git_snapshot()?;
    let unchanged = latest.journal.transactions.is_empty()
        && source_identity(&latest)?.source_token == source.source_token;
    if !unchanged {
        // The staged epoch is never made visible when direct Git publication
        // advanced the object-store identity during the import.
        metrics.record_projection_superseded();
        epoch.apply(projection::OP_SUPERSEDE).await?;
        return Ok(None);
    }
    let ack = if last_refs.is_empty() {
        epoch.apply(projection::OP_PROMOTE).await?
    } else {
        epoch
            .send(projection::OP_PROMOTE_WITH_REFS, &last_refs)
            .await?
    };
    match ack {
        projection::ProjectionAck::Ready { pending } => Ok(Some(pending)),
        _ => Err(crate::Error::Config(
            "projection promotion returned an invalid acknowledgement",
        )),
    }
}

async fn build_epoch_contents(
    epoch: &Epoch<'_>,
    snapshot: &RepositorySnapshot,
) -> crate::Result<Vec<projection::RefRow>> {
    // Hold one bounded batch for the promotion after the origin recheck.
    // Larger snapshots still stream the earlier batches at the same limit.
    let mut refs = reference_rows(snapshot)?;
    let split = refs.len().saturating_sub(1) / REF_BATCH * REF_BATCH;
    let last_refs = refs.split_off(split);
    for batch in refs.chunks(REF_BATCH) {
        epoch.send(projection::OP_REFS, batch).await?;
    }
    Ok(last_refs)
}

fn check_cancelled(cancellation: &CancellationToken) -> crate::Result<()> {
    if cancellation.is_cancelled() {
        return Err(crate::Error::Remote(crab_remote_git::Error::Cancelled));
    }
    Ok(())
}

fn reference_rows(snapshot: &RepositorySnapshot) -> crate::Result<Vec<projection::RefRow>> {
    snapshot
        .manifest
        .refs
        .iter()
        .filter(|(name, _)| !crate::git::actions_event_ref(name))
        .map(|(name, oid)| {
            Ok(projection::RefRow {
                name: name.as_bytes().to_vec(),
                target_oid: decode_sha1(oid)?,
                peeled_oid: snapshot
                    .manifest
                    .peeled_refs
                    .get(name)
                    .map(|oid| decode_sha1(oid))
                    .transpose()?,
            })
        })
        .collect()
}

async fn apply_batch(
    client: &CellClient,
    target: &Uuid,
    operation: u8,
    epoch: u64,
    source: &[u8],
    payload: Vec<u8>,
) -> crate::Result<projection::ProjectionAck> {
    let input = projection::ProjectionBatch {
        operation,
        epoch_id: epoch,
        source: source.to_vec(),
        payload,
    };
    let committed: Committed<projection::ProjectionAck> = client
        .command::<projection::ApplyProjectionBatch>(target, mutation_identity()?, input)
        .await
        .map_err(crate::Error::Cell)?;
    Ok(committed.output)
}

fn mutation_identity() -> crate::Result<MutationIdentity> {
    let now_ms = crate::cells::unix_now_ms()?;
    let expires_at_ms = now_ms
        .checked_add(60_000)
        .ok_or(crate::Error::Config("projection request expiry overflowed"))?;
    Ok(MutationIdentity {
        request_id: Uuid::now_v7(),
        issued_at_ms: now_ms,
        expires_at_ms,
    })
}

fn decode_sha1(value: &str) -> crate::Result<Vec<u8>> {
    if value.len() != 40 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(crate::Error::Config("manifest ref is not a SHA-1"));
    }
    (0..40)
        .step_by(2)
        .map(|index| {
            u8::from_str_radix(&value[index..index + 2], 16)
                .map_err(|_| crate::Error::Config("manifest ref is not a SHA-1"))
        })
        .collect()
}

pub(crate) async fn open_view(
    layout: &StoreLayout<Store>,
) -> crate::Result<crab_read::capsule_protocol::CapsuleRepositoryView> {
    let refs = async {
        let root = crab_metadata::capsule_protocol::load_root(layout)
            .await
            .map_err(metadata_error)?;
        crab_read::capsule_protocol::CapsuleRepositoryCapture::capture(layout.clone(), root, None)
            .await
            .map_err(crate::Error::from)
    };
    // The index record names its own state digest, so its GET can overlap
    // ref capture.
    let (capture, indexes) = tokio::try_join!(refs, load_browse_indexes(layout))?;
    Ok(capture
        .git_view(super::GIT_VIEW_LIMITS)
        .await?
        .with_browse_indexes(indexes))
}

pub(super) async fn load_browse_indexes(
    layout: &StoreLayout<Store>,
) -> crate::Result<Option<crab_metadata::capsule_protocol::BrowseIndexes>> {
    crab_metadata::capsule_protocol::load_browse_indexes(layout)
        .await
        .map_err(|error| match &error {
            crab_metadata::error::MetadataError::CorruptObject { .. }
            | crab_metadata::error::MetadataError::BrowseIndexRecord { .. }
            | crab_metadata::error::MetadataError::Storage {
                source: crab_storage::StorageError::CorruptObject { .. },
            } => crate::Error::BrowseIndexes(Box::new(error)),
            _ => metadata_error(error),
        })
}

fn metadata_error(error: crab_metadata::error::MetadataError) -> crate::Error {
    crate::Error::Settings {
        source: Box::new(error),
    }
}

#[cfg(test)]
#[path = "projection_tests.rs"]
mod tests;
