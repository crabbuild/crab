//! Storage-backed manifest pointer and segmented metadata helpers.

use std::collections::BTreeMap;

use bytes::Bytes;
use crab_storage::{ETag, StorageError, Store, StoreLayout};
use futures_util::{StreamExt, TryStreamExt};

use crate::error::{MetadataError, Result};
use crate::layout_descriptor::{LayoutDescriptor, read_canonical_layout};
use crate::manifests::{
    BulkData, Manifest, PackManifestEntry, compact_pack_index, compact_shard_index,
    validate_manifest_payload, validate_pack_manifest_entry,
};
use crate::ref_journal::{
    RefJournalSnapshot, cleanup_compacted_transactions, list_active_transactions,
    materialize_ref_journal, read_ref_journal_frontier, write_ref_journal_frontier,
};
use crate::segmented::{self, SegmentKind, ShardSegmentEntry};
use crate::segmented_store;

const DEFAULT_HISTORY_READ_CONCURRENCY: usize = 32;
const REPOSITORY_SNAPSHOT_CAPTURE_ATTEMPTS: usize = 3;

/// One validated immutable historical manifest root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestHistoryEntry {
    /// Manifest generation encoded in both the path and body.
    pub generation: u64,
    /// Blake3 digest of the exact stored JSON body.
    pub digest: String,
    /// Full object-store path for diagnostics and GC rooting.
    pub path: String,
    /// Validated historical manifest.
    pub manifest: Manifest,
    /// Stored JSON body size.
    pub size: u64,
}

/// Coherent repository state materialized from the compacted manifest and ref journal.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct RepositorySnapshot {
    /// Validated routing and recipe contract, independent of JSON formatting.
    pub layout: LayoutDescriptor,
    /// Stored compacted manifest before journal overlay.
    pub manifest: Manifest,
    /// Backend CAS token for the compacted manifest.
    pub manifest_etag: String,
    /// Current refs, packs, and shards after committed journal transactions.
    pub journal: RefJournalSnapshot,
}

/// Durable outputs published by one ref-journal compaction pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefJournalCompaction {
    /// Compacted manifest committed by compare-and-swap.
    pub manifest: Manifest,
    /// Exact immutable pack inventory used to build the committed pack index.
    pub packs: Vec<PackManifestEntry>,
    /// Distinct refs changed by the transaction wave folded into this generation.
    pub edited_refs: Vec<String>,
    /// Last ref-lock holder folded for each edited ref, when journal evidence includes it.
    pub edited_ref_lock_holders: BTreeMap<String, String>,
    /// Whether complete generation-bound Git visibility was published before the manifest.
    pub git_visibility_published: bool,
}

impl RepositorySnapshot {
    /// Identify the validated layout and complete captured metadata without copying it.
    ///
    /// This digest is not a GC reservation or a replacement for the Git-only
    /// validation digest. Callers bind repository identity and revalidate freshness.
    pub fn digest(&self) -> Result<String> {
        let mut hasher = blake3::Hasher::new_derive_key("crab repository snapshot v1");
        serde_json::to_writer(&mut hasher, self).map_err(std::io::Error::other)?;
        Ok(hasher.finalize().to_hex().to_string())
    }

    /// Return the current journal-projected manifest with a matching validation digest.
    #[must_use]
    pub fn materialized_manifest(&self) -> Manifest {
        let mut manifest = self.manifest.clone();
        manifest.refs.clone_from(&self.journal.refs);
        manifest.peeled_refs.clone_from(&self.journal.peeled_refs);
        manifest.head.clone_from(&self.journal.head);
        manifest.seal_git_validation();
        manifest
    }
}

fn serialize_manifest(manifest: &Manifest) -> Result<Vec<u8>> {
    serde_json::to_vec_pretty(manifest)
        .map_err(|e| MetadataError::Internal(format!("manifest serialize: {e}")))
}

fn manifest_digest(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

fn parse_history_name(path: &str, prefix: &str) -> Result<(u64, String)> {
    let name = path
        .strip_prefix(prefix)
        .and_then(|suffix| suffix.strip_prefix('/'))
        .ok_or_else(|| MetadataError::CorruptObject {
            path: path.to_owned(),
            reason: "historical manifest is outside its repository history prefix".to_owned(),
        })?;
    let stem = name
        .strip_suffix(".json")
        .ok_or_else(|| MetadataError::CorruptObject {
            path: path.to_owned(),
            reason: "historical manifest key must end in .json".to_owned(),
        })?;
    let (generation, digest) =
        stem.split_once('-')
            .ok_or_else(|| MetadataError::CorruptObject {
                path: path.to_owned(),
                reason: "historical manifest key is missing its digest".to_owned(),
            })?;
    if generation.len() != 20
        || !generation.bytes().all(|byte| byte.is_ascii_digit())
        || digest.len() != 64
        || !digest
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return Err(MetadataError::CorruptObject {
            path: path.to_owned(),
            reason: "historical manifest key has an invalid generation or digest".to_owned(),
        });
    }
    let generation = generation
        .parse::<u64>()
        .map_err(|error| MetadataError::CorruptObject {
            path: path.to_owned(),
            reason: format!("historical manifest generation is invalid: {error}"),
        })?;
    Ok((generation, digest.to_owned()))
}

async fn read_history_entry(
    store: &Store,
    router: &StoreLayout<Store>,
    path: &object_store::path::Path,
) -> Result<ManifestHistoryEntry> {
    let prefix = router.manifest_history_prefix();
    let path_string = path.as_ref().to_owned();
    let (path_generation, path_digest) = parse_history_name(&path_string, prefix.as_ref())?;
    let (body, _) = store.get_with_etag(path).await?;
    let actual_digest = manifest_digest(&body);
    if actual_digest != path_digest {
        return Err(MetadataError::CorruptObject {
            path: path_string,
            reason: format!(
                "historical manifest digest is {actual_digest}, expected {path_digest}"
            ),
        });
    }
    let manifest: Manifest =
        serde_json::from_slice(&body).map_err(|error| MetadataError::CorruptObject {
            path: path.as_ref().to_owned(),
            reason: format!("invalid historical manifest JSON: {error}"),
        })?;
    validate_manifest_payload(&manifest)?;
    if manifest.generation != path_generation {
        return Err(MetadataError::CorruptObject {
            path: path.as_ref().to_owned(),
            reason: format!(
                "historical manifest body generation is {}, expected {path_generation}",
                manifest.generation
            ),
        });
    }
    Ok(ManifestHistoryEntry {
        generation: path_generation,
        digest: path_digest,
        path: path.as_ref().to_owned(),
        manifest,
        size: body.len() as u64,
    })
}

/// List and validate every immutable historical manifest root for a repository.
pub async fn list_manifest_history(
    store: &Store,
    router: &StoreLayout<Store>,
) -> Result<Vec<ManifestHistoryEntry>> {
    list_manifest_history_with_concurrency(store, router, DEFAULT_HISTORY_READ_CONCURRENCY).await
}

/// List and validate immutable historical roots with bounded read concurrency.
pub async fn list_manifest_history_with_concurrency(
    store: &Store,
    router: &StoreLayout<Store>,
    concurrency: usize,
) -> Result<Vec<ManifestHistoryEntry>> {
    let prefix = router.manifest_history_prefix();
    let objects = store.list_prefix(&prefix).await?;
    let mut entries =
        futures_util::stream::iter(objects.into_iter().map(|object| async move {
            read_history_entry(store, router, &object.location).await
        }))
        .buffer_unordered(concurrency.max(1))
        .try_collect::<Vec<_>>()
        .await?;
    entries.sort_unstable_by(|left, right| {
        left.generation
            .cmp(&right.generation)
            .then_with(|| left.digest.cmp(&right.digest))
    });
    Ok(entries)
}

/// List and validate immutable historical roots for one generation only.
pub async fn list_manifest_history_for_generation(
    store: &Store,
    router: &StoreLayout<Store>,
    generation: u64,
) -> Result<Vec<ManifestHistoryEntry>> {
    let history_prefix = router.manifest_history_prefix();
    let generation_prefix = router.manifest_history_generation_prefix(generation);
    let objects = store
        .list_prefix(&history_prefix)
        .await?
        .into_iter()
        .filter(|object| {
            object
                .location
                .as_ref()
                .starts_with(generation_prefix.as_ref())
        })
        .collect::<Vec<_>>();
    let mut entries =
        futures_util::stream::iter(objects.into_iter().map(|object| async move {
            read_history_entry(store, router, &object.location).await
        }))
        .buffer_unordered(DEFAULT_HISTORY_READ_CONCURRENCY)
        .try_collect::<Vec<_>>()
        .await?;
    entries.sort_unstable_by(|left, right| left.digest.cmp(&right.digest));
    Ok(entries)
}

/// Streams validated historical manifests without retaining the complete
/// history listing or body set in memory. Consumers that need deterministic
/// ordering must impose it on their durable mark/output stream; GC only needs
/// each immutable root exactly once.
pub fn stream_manifest_history<'a>(
    store: &'a Store,
    router: &'a StoreLayout<Store>,
    concurrency: usize,
) -> impl futures_util::Stream<Item = Result<ManifestHistoryEntry>> + 'a {
    let prefix = router.manifest_history_prefix();
    let error_prefix = prefix.as_ref().to_owned();
    store
        .inner()
        .list(Some(&prefix))
        .map(move |item| {
            let error_prefix = error_prefix.clone();
            async move {
                let object = item.map_err(|error| MetadataError::Storage {
                    source: crab_storage::map_object_store_error(error, &error_prefix),
                })?;
                read_history_entry(store, router, &object.location).await
            }
        })
        .buffered(concurrency.max(1))
}

/// Select one historical generation, rejecting absent or ambiguous matches.
pub async fn select_manifest_history(
    store: &Store,
    router: &StoreLayout<Store>,
    generation: u64,
    digest: Option<&str>,
) -> Result<ManifestHistoryEntry> {
    if let Some(digest) = digest
        && (digest.len() != 64
            || !digest
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()))
    {
        return Err(MetadataError::Internal(
            "historical manifest digest must be 64 lowercase hexadecimal characters".to_owned(),
        ));
    }
    let mut matches = list_manifest_history_for_generation(store, router, generation)
        .await?
        .into_iter()
        .filter(|entry| digest.is_none_or(|value| entry.digest == value));
    let selected = matches.next().ok_or_else(|| MetadataError::CorruptObject {
        path: router.manifest_history_prefix().as_ref().to_owned(),
        reason: format!("historical manifest generation {generation} was not found"),
    })?;
    if matches.next().is_some() {
        return Err(MetadataError::CorruptObject {
            path: router.manifest_history_prefix().as_ref().to_owned(),
            reason: format!(
                "historical manifest generation {generation} is ambiguous; select a digest"
            ),
        });
    }
    Ok(selected)
}

/// Read one exact historical manifest without enumerating its generation.
pub async fn read_manifest_history_exact(
    store: &Store,
    router: &StoreLayout<Store>,
    generation: u64,
    digest: &str,
) -> Result<Option<ManifestHistoryEntry>> {
    if digest.len() != 64
        || !digest
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return Err(MetadataError::Internal(
            "historical manifest digest must be 64 lowercase hexadecimal characters".to_owned(),
        ));
    }
    let path = router.manifest_history_path(generation, digest);
    match store.head(&path).await {
        Ok(_) => read_history_entry(store, router, &path).await.map(Some),
        Err(StorageError::NotFound { .. }) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

async fn archive_manifest(
    store: &Store,
    router: &StoreLayout<Store>,
    manifest: &Manifest,
) -> Result<ManifestHistoryEntry> {
    validate_manifest_payload(manifest)?;
    let body = serialize_manifest(manifest)?;
    let digest = manifest_digest(&body);
    let path = router.manifest_history_path(manifest.generation, &digest);
    store.put_exact(&path, Bytes::from(body)).await?;
    read_history_entry(store, router, &path).await
}

/// Read the manifest pointer and return it with its backend ETag.
pub async fn read_manifest(
    store: &Store,
    router: &StoreLayout<Store>,
) -> Result<(Manifest, String)> {
    let (manifest, version) = read_manifest_version(store, router).await?;
    Ok((manifest, version.e_tag.unwrap_or_default()))
}

async fn read_manifest_version(
    store: &Store,
    router: &StoreLayout<Store>,
) -> Result<(Manifest, ETag)> {
    let path = router.manifest_path();
    let (body, etag) = store.get_with_etag(&path).await?;
    let manifest: Manifest =
        serde_json::from_slice(&body).map_err(|e| MetadataError::CorruptObject {
            path: path.as_ref().to_string(),
            reason: format!("invalid manifest JSON: {e}"),
        })?;
    validate_manifest_payload(&manifest)?;
    Ok((manifest, etag))
}

/// Read one coherent repository view including independently committed refs.
pub async fn read_repository_snapshot(
    store: &Store,
    router: &StoreLayout<Store>,
) -> Result<RepositorySnapshot> {
    for attempt in 1..=REPOSITORY_SNAPSHOT_CAPTURE_ATTEMPTS {
        // Markers are captured first so compaction may safely remove them after
        // publishing a newer manifest without stranding an old-manifest reader.
        let active_transactions = list_active_transactions(store, router).await?;
        let (manifest, manifest_etag) = read_manifest(store, router).await?;
        // Preserve the absent-manifest contract for uninitialized metadata readers,
        // but never return repository state without its authoritative layout.
        let layout = read_canonical_layout(store, router).await?;
        let packs = if manifest.pack_index_hash.is_empty() {
            Vec::new()
        } else {
            read_bulk_pack_list(store, router, &manifest.pack_index_hash).await?
        };
        let shards = if manifest.shard_index_hash.is_empty() {
            Vec::new()
        } else {
            read_bulk_shard_list(store, router, &manifest.shard_index_hash).await?
        };
        let journal = match materialize_ref_journal(
            store,
            router,
            &manifest,
            &packs,
            &shards,
            &active_transactions,
        )
        .await
        {
            Ok(journal) => journal,
            Err(error) if attempt < REPOSITORY_SNAPSHOT_CAPTURE_ATTEMPTS => {
                let current_transactions = list_active_transactions(store, router).await?;
                let (_, current_etag) = read_manifest(store, router).await?;
                if current_etag == manifest_etag && current_transactions == active_transactions {
                    return Err(error);
                }
                tracing::debug!(
                    attempt,
                    "repository snapshot crossed a manifest or journal compaction boundary; retrying capture"
                );
                continue;
            }
            Err(error) => return Err(error),
        };
        // Repository-open validation may predate this capture. Recheck its boundary
        // so an invalid current descriptor cannot authorize the returned snapshot.
        if read_canonical_layout(store, router).await? != layout {
            return Err(MetadataError::CorruptObject {
                path: router.layout_descriptor_path().to_string(),
                reason: "repository layout changed during snapshot capture".to_owned(),
            });
        }
        return Ok(RepositorySnapshot {
            layout,
            manifest,
            manifest_etag,
            journal,
        });
    }
    Err(MetadataError::Internal(
        "repository snapshot capture exhausted its retry budget".to_owned(),
    ))
}

/// Reuse a verified snapshot when its complete mutable dependency set is unchanged.
pub async fn read_repository_snapshot_reusing(
    store: &Store,
    router: &StoreLayout<Store>,
    previous: &RepositorySnapshot,
) -> Result<RepositorySnapshot> {
    // Capture markers before the manifest, matching the full snapshot's
    // compaction-boundary ordering. Any mismatch falls back to that full path.
    let active = list_active_transactions(store, router).await?;
    let (manifest, manifest_etag) = read_manifest(store, router).await?;
    let layout = read_canonical_layout(store, router).await?;
    let transactions_unchanged = active.len() == previous.journal.transactions.len()
        && previous
            .journal
            .transactions
            .iter()
            .all(|transaction| active.contains(transaction));
    if manifest == previous.manifest
        && manifest_etag == previous.manifest_etag
        && layout == previous.layout
        && transactions_unchanged
    {
        return Ok(previous.clone());
    }
    read_repository_snapshot(store, router).await
}

/// Fold committed journal transactions into one bounded manifest snapshot.
///
/// Immutable indexes and the matching frontier are written before the
/// manifest CAS. A concurrent journal commit remains above the recorded
/// frontier and is therefore visible in the next repository snapshot.
pub async fn compact_ref_journal(
    store: &Store,
    router: &StoreLayout<Store>,
    created_at: String,
    pusher: Option<String>,
    session_id: String,
) -> Result<Option<RefJournalCompaction>> {
    let snapshot = read_repository_snapshot(store, router).await?;
    if snapshot.journal.transactions.is_empty() {
        return Ok(None);
    }
    let generation = snapshot
        .manifest
        .generation
        .checked_add(1)
        .ok_or_else(|| MetadataError::Internal("manifest generation overflow".to_owned()))?;
    let (shard_index_hash, _, shard_index) =
        compact_shard_index(generation, &snapshot.journal.shards)?;
    let (pack_index_hash, _, pack_index) = compact_pack_index(generation, &snapshot.journal.packs)?;
    upload_segmented_bulk(
        store,
        router,
        &BulkData {
            shard_index,
            pack_index,
        },
    )
    .await?;

    let mut manifest = snapshot.manifest.clone();
    manifest.generation = generation;
    manifest.created_at = created_at;
    manifest.pusher = pusher;
    manifest.session_id = session_id;
    manifest.refs.clone_from(&snapshot.journal.refs);
    manifest
        .peeled_refs
        .clone_from(&snapshot.journal.peeled_refs);
    manifest.head.clone_from(&snapshot.journal.head);
    manifest.shard_index_hash = shard_index_hash;
    manifest.pack_index_hash = pack_index_hash;
    // The old summary does not cover journal-only ref advances.
    manifest.commit_graph_hash = None;
    manifest.path_state_hash = None;
    manifest.seal_git_validation();
    let mut edited_refs = snapshot
        .journal
        .ordered_edits
        .iter()
        .map(|edit| edit.ref_name.clone())
        .collect::<Vec<_>>();
    edited_refs.sort_unstable();
    edited_refs.dedup();
    let mut edited_ref_lock_holders = BTreeMap::new();
    for edit in &snapshot.journal.ordered_edits {
        match &edit.lock_holder {
            Some(holder) => {
                edited_ref_lock_holders.insert(edit.ref_name.clone(), holder.clone());
            }
            None => {
                edited_ref_lock_holders.remove(&edit.ref_name);
            }
        }
    }

    // A catalog-bound base proof can be carried forward as ordinal edits. The
    // owner finishes that small handoff after publishing the target catalog,
    // avoiding a repository-sized OID materialization during compaction.
    let compacted_transactions = snapshot.journal.transactions.clone();
    let visibility_deferred = crate::git_visibility::prepare_catalog_journal_edits(
        store,
        router,
        &snapshot.manifest,
        &snapshot.journal.ordered_edits,
        &manifest.refs,
        generation,
        &manifest.pack_index_hash,
        &manifest.git_validation_digest,
    )
    .await?;
    let git_visibility_published = if visibility_deferred {
        write_ref_journal_frontier(store, router, &manifest, &snapshot.journal.visible_heads)
            .await?;
        false
    } else if let Some(visibility) = crate::git_visibility::compact_journal_edits(
        store,
        router,
        &snapshot.manifest,
        &snapshot.journal.ordered_edits,
        generation,
        &manifest.pack_index_hash,
        &manifest.git_validation_digest,
        &manifest.refs,
    )
    .await?
    {
        futures_util::future::try_join(
            crate::git_visibility::upload_if_absent(store, router, &visibility),
            write_ref_journal_frontier(store, router, &manifest, &snapshot.journal.visible_heads),
        )
        .await?;
        true
    } else {
        write_ref_journal_frontier(store, router, &manifest, &snapshot.journal.visible_heads)
            .await?;
        false
    };

    write_manifest_cas(store, router, &manifest, &snapshot.manifest_etag).await?;
    cleanup_compacted_transactions(store, router, &compacted_transactions).await;
    Ok(Some(RefJournalCompaction {
        manifest,
        packs: snapshot.journal.packs,
        edited_refs,
        edited_ref_lock_holders,
        git_visibility_published,
    }))
}

/// Read the segmented shard-index object and parse it into shard hashes.
pub async fn read_bulk_shard_list(
    store: &Store,
    router: &StoreLayout<Store>,
    hash: &str,
) -> Result<Vec<String>> {
    segmented_store::read_records::<ShardSegmentEntry>(store, router, SegmentKind::Shard, hash)
        .await
        .map(|entries| entries.into_iter().map(|entry| entry.shard_hash).collect())
}

/// Visit shard-list records one at a time, keeping at most one metadata
/// segment decoded in memory. This is the production path for bucket GC root
/// discovery; callers that need a complete vector should use
/// [`read_bulk_shard_list`] explicitly.
pub async fn visit_bulk_shard_list<F, Fut, E>(
    store: &Store,
    router: &StoreLayout<Store>,
    hash: &str,
    visit: F,
) -> std::result::Result<(), E>
where
    F: FnMut(ShardSegmentEntry) -> Fut,
    Fut: std::future::Future<Output = std::result::Result<(), E>>,
    E: From<MetadataError>,
{
    segmented_store::visit_records::<ShardSegmentEntry, _, _, E>(
        store,
        router,
        SegmentKind::Shard,
        hash,
        visit,
    )
    .await
}

/// Read a shard index while enforcing a caller-provided record limit.
pub async fn read_bulk_shard_list_with_limit(
    store: &Store,
    router: &StoreLayout<Store>,
    hash: &str,
    max_records: u64,
) -> Result<Vec<String>> {
    let entries = segmented_store::read_records_with_limit::<ShardSegmentEntry>(
        store,
        router,
        SegmentKind::Shard,
        hash,
        max_records,
    )
    .await?;
    Ok(entries.into_iter().map(|entry| entry.shard_hash).collect())
}

/// Read the segmented pack-index object and parse it into pack records.
pub async fn read_bulk_pack_list(
    store: &Store,
    router: &StoreLayout<Store>,
    hash: &str,
) -> Result<Vec<PackManifestEntry>> {
    let packs =
        segmented_store::read_records::<PackManifestEntry>(store, router, SegmentKind::Pack, hash)
            .await?;
    for pack in &packs {
        validate_pack_manifest_entry(pack)?;
    }
    Ok(packs)
}

/// Read a pack index while enforcing a caller-provided record limit.
pub async fn read_bulk_pack_list_with_limit(
    store: &Store,
    router: &StoreLayout<Store>,
    hash: &str,
    max_records: u64,
) -> Result<Vec<PackManifestEntry>> {
    let packs = segmented_store::read_records_with_limit::<PackManifestEntry>(
        store,
        router,
        SegmentKind::Pack,
        hash,
        max_records,
    )
    .await?;
    for pack in &packs {
        validate_pack_manifest_entry(pack)?;
    }
    Ok(packs)
}

/// Visit pack-list records one at a time without retaining the complete
/// pack inventory. The bounded segment reader validates each record before
/// handing it to the caller.
pub async fn visit_bulk_pack_list<V, E>(
    store: &Store,
    router: &StoreLayout<Store>,
    hash: &str,
    visitor: &mut V,
) -> std::result::Result<(), E>
where
    V: segmented_store::AsyncRecordVisitor<PackManifestEntry, E>,
    E: From<MetadataError>,
{
    segmented_store::visit_records_async::<PackManifestEntry, _, E>(
        store,
        router,
        SegmentKind::Pack,
        hash,
        visitor,
    )
    .await
}

/// Read a shard segment index by hash.
pub async fn read_shard_index(
    store: &Store,
    router: &StoreLayout<Store>,
    hash: &str,
) -> Result<segmented::SegmentIndex> {
    segmented_store::read_index(store, router, SegmentKind::Shard, hash).await
}

/// Read a pack segment index by hash.
pub async fn read_pack_index(
    store: &Store,
    router: &StoreLayout<Store>,
    hash: &str,
) -> Result<segmented::SegmentIndex> {
    segmented_store::read_index(store, router, SegmentKind::Pack, hash).await
}

/// Upload pending segmented metadata objects if they are absent.
pub async fn upload_segmented_bulk(
    store: &Store,
    router: &StoreLayout<Store>,
    bulk: &BulkData,
) -> Result<()> {
    futures_util::future::try_join(
        segmented_store::upload_write(store, router, &bulk.shard_index),
        segmented_store::upload_write(store, router, &bulk.pack_index),
    )
    .await
    .map(|_| ())
}

/// Upload a bulk manifest object if it does not already exist.
pub async fn upload_bulk_if_absent(
    store: &Store,
    router: &StoreLayout<Store>,
    prefix: &str,
    hash: &str,
    bytes: &[u8],
) -> Result<()> {
    let path = router.bulk_manifest_path(prefix, hash);
    match store.head(&path).await {
        Ok(_) => Ok(()),
        Err(StorageError::NotFound { .. }) => store.put(&path, Bytes::from(bytes.to_vec())).await,
        Err(e) => Err(e),
    }
    .map_err(MetadataError::from)
}

/// Conditional-PUT the manifest pointer with `If-Match: {etag}`.
///
/// Failures after attempting the update preserve commit uncertainty, except
/// explicit failed preconditions. The candidate digest is diagnostic evidence,
/// not proof that this caller committed; do not automatically replay uncertainty.
pub async fn write_manifest_cas(
    store: &Store,
    router: &StoreLayout<Store>,
    manifest: &Manifest,
    etag: &str,
) -> Result<String> {
    validate_manifest_payload(manifest)?;
    let (current, update_version) = read_manifest_version(store, router).await?;
    if update_version.e_tag.as_deref().unwrap_or_default() != etag {
        return Err(MetadataError::ManifestCasConflict {
            path: router.manifest_path().as_ref().to_owned(),
            expected_etag: Some(etag.to_owned()),
        });
    }
    carry_ref_journal_frontier(store, router, &current, manifest).await?;
    archive_manifest(store, router, &current).await?;
    let path = router.manifest_path();
    let body = serialize_manifest(manifest)?;
    // GCS requires the object version; S3 and Azure require the ETag. Keep
    // both from this same read so conditional publication works across providers.
    let candidate_digest = blake3::hash(&body).to_hex().to_string();
    let new_etag = store
        .update(&path, Bytes::from(body), update_version)
        .await
        .map_err(|source| match source {
            // The storage update contract reports a failed conditional write
            // separately. Other failures cannot authorize replay after the CAS.
            source @ StorageError::StateConflict { .. } => MetadataError::from(source),
            source => MetadataError::ManifestCommitUncertain {
                path: path.to_string(),
                candidate_digest,
                source: Box::new(source),
            },
        })?;
    Ok(new_etag.e_tag.unwrap_or_default())
}

async fn carry_ref_journal_frontier(
    store: &Store,
    router: &StoreLayout<Store>,
    current: &Manifest,
    next: &Manifest,
) -> Result<()> {
    if read_ref_journal_frontier(store, router, next)
        .await?
        .is_some()
    {
        return Ok(());
    }
    let Some(frontier) = read_ref_journal_frontier(store, router, current).await? else {
        return Ok(());
    };
    write_ref_journal_frontier(store, router, next, &frontier.heads).await
}

/// PUT the manifest pointer with `If-None-Match: *` for first-time creation.
pub async fn create_manifest(
    store: &Store,
    router: &StoreLayout<Store>,
    manifest: &Manifest,
) -> Result<()> {
    create_manifest_with_etag(store, router, manifest)
        .await
        .map(|_| ())
}

/// PUT the manifest pointer with `If-None-Match: *`, returning the backend CAS token.
pub async fn create_manifest_with_etag(
    store: &Store,
    router: &StoreLayout<Store>,
    manifest: &Manifest,
) -> Result<String> {
    validate_manifest_payload(manifest)?;
    let path = router.manifest_path();
    let body = serialize_manifest(manifest)?;
    let etag = store
        .create_strict_with_etag(&path, Bytes::from(body))
        .await?;
    Ok(etag.e_tag.unwrap_or_default())
}

#[cfg(test)]
#[path = "manifest_store_tests.rs"]
mod tests;
