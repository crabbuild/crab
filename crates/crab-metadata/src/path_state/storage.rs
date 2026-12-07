use bytes::Bytes;
use crab_storage::{ETag, StorageError, Store, StoreLayout};
use object_store::{ObjectStore, path::Path};
use std::sync::Arc;

use super::{
    PathStateBuild, PathStateCheckpoint, PathStateDescriptor, PathStateIndex, PathStateWrite,
    Result, corrupt_at, corruption, decode_layer, path_state_checkpoint_path,
    validate_descriptor_shape,
};
use crate::{
    error::MetadataError, split_commit_graph::SplitCommitGraph, validation::validate_content_hash,
};

/// Load and verify only the path-state descriptor.
pub async fn load_path_state_descriptor(
    store: &Store,
    layout: &StoreLayout<Store>,
    descriptor_hash: &str,
    max_bytes: u64,
) -> Result<PathStateDescriptor> {
    load_path_state_descriptor_with_size(store, layout, descriptor_hash, max_bytes)
        .await
        .map(|(descriptor, _)| descriptor)
}

pub(super) async fn load_path_state_descriptor_with_size(
    store: &Store,
    layout: &StoreLayout<Store>,
    descriptor_hash: &str,
    max_bytes: u64,
) -> Result<(PathStateDescriptor, u64)> {
    validate_content_hash(
        descriptor_hash,
        "path-state descriptor hash",
        "path-state descriptor",
    )?;
    let descriptor_path = layout.bulk_manifest_path("path-state", descriptor_hash);
    let expected = decode_hash(descriptor_hash, descriptor_path.as_ref())?;
    let descriptor_bytes = store
        .verify_bounded(
            &descriptor_path,
            &expected,
            max_bytes.min(super::MAX_DESCRIPTOR_BYTES),
        )
        .await?;
    let descriptor_bytes_len = descriptor_bytes.len() as u64;
    let descriptor = serde_json::from_slice(&descriptor_bytes).map_err(|source| {
        MetadataError::CorruptObject {
            path: descriptor_path.to_string(),
            reason: format!("invalid path-state descriptor: {source}"),
        }
    })?;
    validate_descriptor_shape(&descriptor)?;
    Ok((descriptor, descriptor_bytes_len))
}

/// Load and verify a complete path-state index.
pub async fn load_path_state(
    store: &Store,
    layout: &StoreLayout<Store>,
    descriptor_hash: &str,
    graph: &SplitCommitGraph,
    max_bytes: u64,
) -> Result<PathStateIndex> {
    load_path_state_bound(store, layout, descriptor_hash, graph, max_bytes, true).await
}

async fn load_path_state_prefix(
    store: &Store,
    layout: &StoreLayout<Store>,
    descriptor_hash: &str,
    graph: &SplitCommitGraph,
    max_bytes: u64,
) -> Result<PathStateIndex> {
    load_path_state_bound(store, layout, descriptor_hash, graph, max_bytes, false).await
}

async fn load_path_state_bound(
    store: &Store,
    layout: &StoreLayout<Store>,
    descriptor_hash: &str,
    graph: &SplitCommitGraph,
    max_bytes: u64,
    complete: bool,
) -> Result<PathStateIndex> {
    let (descriptor, mut fetched) =
        load_path_state_descriptor_with_size(store, layout, descriptor_hash, max_bytes).await?;
    let descriptor_path = layout.bulk_manifest_path("path-state", descriptor_hash);
    let mut layers = Vec::new();
    layers
        .try_reserve_exact(descriptor.layers.len())
        .map_err(|_| corruption("path-state layer allocation exceeds capacity"))?;
    let mut audit = crate::pages::PageAudit::new(max_bytes.saturating_sub(fetched));
    for reference in &descriptor.layers {
        fetched = fetched
            .checked_add(reference.decoded_bytes())
            .ok_or_else(|| corruption("path-state byte count overflows"))?;
        if fetched > max_bytes {
            return corrupt_at(
                descriptor_path.as_ref(),
                "path-state index exceeds its byte limit",
            );
        }
        let path = layout.repo_path(&reference.path);
        let expected = decode_hash(&reference.hash, path.as_ref())?;
        let bytes = store
            .verify_bounded(&path, &expected, reference.bytes)
            .await?;
        if bytes.len() as u64 != reference.bytes {
            return corrupt_at(path.as_ref(), "path-state layer length mismatch");
        }
        layers.push(decode_layer(&bytes, reference, path.as_ref(), &mut audit)?);
    }
    if complete {
        PathStateIndex::new(descriptor, layers, graph)
    } else {
        PathStateIndex::new_prefix(descriptor, layers, graph)
    }
}

/// Load a verified resumable prefix for the current commit graph.
pub async fn load_path_state_checkpoint(
    store: &Store,
    layout: &StoreLayout<Store>,
    graph: &SplitCommitGraph,
    max_bytes: u64,
) -> Result<Option<PathStateIndex>> {
    let Some(checkpoint) =
        load_path_state_checkpoint_record(store, layout, &graph.descriptor.git_validation_digest)
            .await?
    else {
        return Ok(None);
    };
    if !checkpoint_matches(&checkpoint, graph, &graph.ordinal_digest()) {
        return Ok(None);
    }
    let index =
        load_path_state_prefix(store, layout, &checkpoint.descriptor_hash, graph, max_bytes)
            .await?;
    if index.descriptor.commit_count != checkpoint.commit_count {
        let path = layout.repo_path(&path_state_checkpoint_path(
            &graph.descriptor.git_validation_digest,
        ));
        return corrupt_at(
            path.as_ref(),
            "path-state checkpoint count does not match its descriptor",
        );
    }
    Ok(Some(index))
}

/// Load and validate the bounded mutable checkpoint record without its layers.
pub async fn load_path_state_checkpoint_record(
    store: &Store,
    layout: &StoreLayout<Store>,
    git_validation_digest: &str,
) -> Result<Option<PathStateCheckpoint>> {
    validate_content_hash(
        git_validation_digest,
        "path-state checkpoint Git validation digest",
        "path-state checkpoint",
    )?;
    let path = layout.repo_path(&path_state_checkpoint_path(git_validation_digest));
    let bytes = match store.get_with_etag_bounded(&path, 64 * 1024).await {
        Ok((bytes, _)) => bytes,
        Err(StorageError::NotFound { .. }) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let checkpoint: PathStateCheckpoint =
        serde_json::from_slice(&bytes).map_err(|source| MetadataError::CorruptObject {
            path: path.to_string(),
            reason: format!("invalid path-state checkpoint: {source}"),
        })?;
    validate_content_hash(
        &checkpoint.descriptor_hash,
        "path-state checkpoint descriptor hash",
        path.as_ref(),
    )?;
    if checkpoint.version != 1 || checkpoint.git_validation_digest != git_validation_digest {
        return corrupt_at(path.as_ref(), "path-state checkpoint identity is invalid");
    }
    Ok(Some(checkpoint))
}

/// Publish resumable progress after its immutable descriptor is durable.
///
/// `replace_descriptor_hash` permits regression only from a checkpoint the
/// caller already failed to verify; ordinary writers remain monotonic.
pub async fn publish_path_state_checkpoint(
    store: &Store,
    layout: &StoreLayout<Store>,
    graph: &SplitCommitGraph,
    descriptor_hash: &str,
    commit_count: u32,
    replace_descriptor_hash: Option<&str>,
) -> Result<()> {
    PathStateBuild::new(graph)
        .publish_checkpoint(
            store,
            layout,
            descriptor_hash,
            commit_count,
            replace_descriptor_hash,
        )
        .await
}

impl PathStateBuild<'_> {
    /// Publish a checkpoint after its immutable descriptor is durable.
    pub async fn publish_checkpoint(
        &mut self,
        store: &Store,
        layout: &StoreLayout<Store>,
        descriptor_hash: &str,
        commit_count: u32,
        replace_descriptor_hash: Option<&str>,
    ) -> Result<()> {
        publish_bound_checkpoint(
            store,
            layout,
            self,
            descriptor_hash,
            commit_count,
            replace_descriptor_hash,
        )
        .await
    }
}

pub(super) struct CheckpointVersion {
    store: Arc<dyn ObjectStore>,
    path: Path,
    commit_count: u32,
    etag: ETag,
}

async fn publish_bound_checkpoint(
    store: &Store,
    layout: &StoreLayout<Store>,
    build: &mut PathStateBuild<'_>,
    descriptor_hash: &str,
    commit_count: u32,
    replace_descriptor_hash: Option<&str>,
) -> Result<()> {
    let graph = build.graph;
    validate_content_hash(
        descriptor_hash,
        "path-state checkpoint descriptor hash",
        "path-state checkpoint",
    )?;
    let checkpoint = PathStateCheckpoint {
        version: 1,
        generation: graph.descriptor.generation,
        pack_index_hash: graph.descriptor.pack_index_hash.clone(),
        git_validation_digest: graph.descriptor.git_validation_digest.clone(),
        commit_ordinal_digest: build.ordinal_digest.clone(),
        commit_count,
        descriptor_hash: descriptor_hash.to_owned(),
    };
    let bytes = Bytes::from(serde_json::to_vec(&checkpoint).map_err(|source| {
        MetadataError::Internal(format!("path-state checkpoint encode: {source}"))
    })?);
    let path = layout.repo_path(&path_state_checkpoint_path(
        &graph.descriptor.git_validation_digest,
    ));
    let previous = build.checkpoint.take().filter(|previous| {
        previous.commit_count < commit_count
            && previous.path == path
            && Arc::ptr_eq(&previous.store, store.inner())
    });
    // Reuse only the exact version written to this origin. After a conflict
    // reload the durable checkpoint and check that the next write advances it.
    let mut known = previous.map(|previous| previous.etag);
    let attempts = 3 + usize::from(known.is_some());
    for attempt in 1..=attempts {
        let etag = if let Some(etag) = known.take() {
            Some(etag)
        } else {
            match store.get_with_etag_bounded(&path, 64 * 1024).await {
                Ok((current, etag)) => {
                    if serde_json::from_slice::<PathStateCheckpoint>(&current)
                        .ok()
                        .filter(|current| checkpoint_matches(current, graph, &build.ordinal_digest))
                        .is_some_and(|current| {
                            current.commit_count >= commit_count
                                && replace_descriptor_hash != Some(current.descriptor_hash.as_str())
                        })
                    {
                        return Ok(());
                    }
                    Some(etag)
                }
                Err(StorageError::NotFound { .. }) => None,
                Err(error) => return Err(error.into()),
            }
        };
        let updated = match etag {
            Some(etag) => store.update(&path, bytes.clone(), etag).await,
            None => store.create_strict_with_etag(&path, bytes.clone()).await,
        };
        match updated {
            Ok(etag) => {
                build.checkpoint = Some(CheckpointVersion {
                    store: Arc::clone(store.inner()),
                    path,
                    commit_count,
                    etag,
                });
                return Ok(());
            }
            Err(StorageError::StateConflict { .. }) if attempt < attempts => continue,
            Err(error) => return Err(error.into()),
        }
    }
    Err(MetadataError::Internal(
        "path-state checkpoint CAS retries exhausted".to_owned(),
    ))
}

fn checkpoint_matches(
    checkpoint: &PathStateCheckpoint,
    graph: &SplitCommitGraph,
    ordinal_digest: &str,
) -> bool {
    checkpoint.version == 1
        && checkpoint.generation == graph.descriptor.generation
        && checkpoint.pack_index_hash == graph.descriptor.pack_index_hash
        && checkpoint.git_validation_digest == graph.descriptor.git_validation_digest
        && checkpoint.commit_ordinal_digest == ordinal_digest
        && checkpoint.commit_count <= graph.descriptor.commit_count
}

/// Verify the changed layers and descriptor are durable within the reader byte limit.
pub async fn upload_path_state(
    store: &Store,
    layout: &StoreLayout<Store>,
    write: &PathStateWrite,
    max_bytes: u64,
) -> Result<()> {
    // Include retained layers, not only this checkpoint's suffix. A durable
    // pointer to an index its reader cannot load is never valid readiness.
    let bytes = write.index.descriptor.layers.iter().try_fold(
        write.descriptor_bytes.len() as u64,
        |total, layer| {
            total
                .checked_add(layer.decoded_bytes())
                .ok_or_else(|| corruption("path-state byte count overflows"))
        },
    )?;
    if bytes > max_bytes {
        return Err(MetadataError::PathStateSize {
            bytes,
            maximum: max_bytes,
        });
    }
    let layers = async {
        for layer in &write.layers {
            crate::derived_index::upload(
                store,
                &layout.repo_path(&layer.reference.path),
                &layer.reference.hash,
                &layer.bytes,
            )
            .await?;
        }
        Ok(())
    };
    let path = layout.bulk_manifest_path("path-state", &write.descriptor_hash);
    let descriptor = crate::derived_index::upload(
        store,
        &path,
        &write.descriptor_hash,
        &write.descriptor_bytes,
    );
    // Neither object advertises readiness. Drain both writes before the caller
    // publishes their checkpoint or releases its GC writer fence.
    let (layers, descriptor) = futures_util::future::join(layers, descriptor).await;
    layers.and(descriptor)
}

fn decode_hash(value: &str, path: &str) -> Result<[u8; 32]> {
    blake3::Hash::from_hex(value)
        .map(|hash| *hash.as_bytes())
        .map_err(|source| MetadataError::CorruptObject {
            path: path.to_owned(),
            reason: format!("invalid content hash: {source}"),
        })
}
