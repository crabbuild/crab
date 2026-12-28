//! Stock Hub copy negotiation and destination-side binding of native pointers.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use crab_coordination::read_retention_runtime::{ReadRetentionPin, RetainedRead};
use crab_metadata::capsule_protocol::{
    FileCatalogEntry, MAX_CATALOG_BYTES, PointerCatalog, ShardCatalogEntry,
};
use crab_storage::{Store, StoreLayout};
use crab_types::pointer::Pointer;
use crab_xet::{
    hash::{MerkleHash, compute_data_hash},
    shard::{MAX_PUSH_SHARD_SIZE_BYTES, MDBFileInfo, ShardReader},
};
use futures_util::{StreamExt as _, TryStreamExt as _, stream};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Caller, Hub, HubError, dedup, hub, xet};
use crate::{
    api::{artifact_content::Capture, read_admission},
    auth::Principal,
    cells::{
        Address, CellClient, Error as CellError,
        xet_index::{self, CopySource, FileIdentity, Hash, Partition},
    },
    repository::Repository,
};

const COPY_BATCH: usize = 500;

#[derive(Deserialize)]
pub(super) struct Duplicate {
    target: Target,
    files: Vec<SourceFile>,
}

#[derive(Deserialize)]
struct Target {
    #[serde(rename = "type")]
    kind: String,
    name: String,
}

#[derive(Deserialize)]
struct SourceFile {
    #[serde(rename = "xetHash")]
    xet_hash: String,
    sha256: String,
}

/// Stages copy intent under the credential and repository that will commit it.
pub(super) async fn duplicate(
    State(hub): State<Hub>,
    Caller(principal): Caller,
    Path((kind, owner, name)): Path<(String, String, String)>,
    Json(request): Json<Duplicate>,
) -> Result<Json<Value>, HubError> {
    let (source, _) = hub.admit(&principal, &kind, &owner, &name).await?;
    let (owner, name) = request.target.name.split_once('/').ok_or_else(invalid)?;
    if owner.is_empty() || name.is_empty() || name.contains('/') {
        return Err(invalid());
    }
    let kind = match request.target.kind.as_str() {
        "model" => "models",
        "dataset" => "datasets",
        "space" => "spaces",
        _ => return Err(invalid()),
    };
    let route = format!(
        "/api/{kind}/{}/{}",
        urlencoding::encode(owner),
        urlencoding::encode(name),
    );
    super::repository_of(&hub.server, &route, None).await?;
    let (target, _) = hub
        .writer(
            &principal.clone().with_repository_owner(None),
            kind,
            owner,
            name,
        )
        .await?;
    let credential = credential(&principal)?;
    same_content_store(&source, &target)?;
    if !(1..=COPY_BATCH).contains(&request.files.len()) {
        return Err(invalid());
    }
    let keys = request
        .files
        .into_iter()
        .map(|file| {
            let native: Hash = xet::file_hash(&file.xet_hash)?.into();
            let sha = super::commit::sha256(&file.sha256).ok_or_else(invalid)?;
            Ok((native, sha))
        })
        .collect::<Result<BTreeSet<_>, HubError>>()?;
    let _permit =
        read_admission::acquire_metadata(&hub.server).map_err(|_| HubError::unavailable())?;
    let identities = dedup::file_identities(
        &hub.server,
        source.id,
        keys.iter().map(|(native, _)| *native).collect(),
    )
    .await;
    let (catalog, _retained) =
        source_files(&hub, &source, keys.iter().map(|(hash, _)| *hash).collect()).await?;
    let mut batches: BTreeMap<_, Vec<_>> = BTreeMap::new();
    let mut sha256s = BTreeSet::new();
    // The client sends a filename without its revision. Require membership
    // in the authorized source catalog, which also covers historical files.
    for (hash, sha256) in keys {
        let identity = identities
            .get(&hash)
            .copied()
            .filter(|entry| entry.sha256 == sha256 && published(&catalog, entry))
            .ok_or_else(missing)?;
        if !sha256s.insert(sha256) {
            return Err(invalid());
        }
        let grant = CopySource {
            repository: source.id,
            source_epoch: source.ownership_epoch,
            target_epoch: target.ownership_epoch,
            identity,
        };
        batches
            .entry(Partition::for_key(target.id, &sha256))
            .or_default()
            .push(grant);
    }
    let cells = hub.server.cells().ok_or_else(HubError::unavailable)?;
    stream::iter(batches)
        .map(|(partition, grants)| {
            dedup::write_partition::<xet_index::RecordCopies>(
                &cells,
                partition,
                (credential, grants),
            )
        })
        .buffer_unordered(8)
        .try_for_each(|()| async { Ok(()) })
        .await
        .map_err(dedup::index_error)?;
    Ok(Json(json!({"failed": []})))
}

fn credential(principal: &Principal) -> Result<Uuid, HubError> {
    principal
        .personal_token()
        .map(|token| token.grant_identity().0)
        .ok_or_else(|| {
            HubError::new(
                StatusCode::FORBIDDEN,
                "A personal access token is required for a copy",
            )
        })
}

fn invalid() -> HubError {
    HubError::bad_request("The Hub copy request is invalid")
}

fn missing() -> HubError {
    HubError::bad_request("The authorized source does not hold the verified native file")
}

pub(super) fn same_content_store(source: &Repository, target: &Repository) -> Result<(), HubError> {
    if source.layout.global_prefix() != target.layout.global_prefix()
        || source.layout.store().bucket_identity() != target.layout.store().bucket_identity()
    {
        return Err(HubError::bad_request(
            "A native copy requires a shared content store",
        ));
    }
    Ok(())
}

fn published(catalog: &PointerCatalog, identity: &FileIdentity) -> bool {
    catalog
        .files()
        .get(&hub::xet_hash(&identity.hash))
        .is_some_and(|file| file.size() == identity.size)
}

async fn source_files(
    hub: &Hub,
    source: &Repository,
    hashes: Vec<Hash>,
) -> Result<(PointerCatalog, RetainedRead), HubError> {
    hub.server
        .catch_up(source)
        .await
        .map_err(HubError::service)?;
    let capture = Capture::observe(&hub.server, &source.layout)
        .await
        .map_err(HubError::content)?;
    let view = source
        .open_git_view(&hub.server)
        .await
        .map_err(HubError::service)?;
    let lookup = view
        .pointer_catalog_lookup(&source.layout, MAX_CATALOG_BYTES)
        .map_err(HubError::content)?;
    let retained = capture
        .retain(&source.layout, &view, &lookup)
        .await
        .map_err(HubError::content)?;
    let hashes = hashes
        .into_iter()
        .map(|hash| hub::xet_hash(&hash))
        .collect::<Vec<_>>();
    let catalog = lookup
        .files(source.layout.store(), &hashes)
        .await
        .map_err(HubError::content)?;
    retained
        .pin()
        .map_err(|_| HubError::unavailable())?
        .ensure_valid()
        .map_err(|_| HubError::unavailable())?;
    Ok((catalog, retained))
}

#[derive(Default)]
pub(super) struct Resolved {
    pub(super) pointers: BTreeMap<Hash, Pointer>,
    pub(super) shared: PointerCatalog,
    pub(super) mixed: BTreeMap<Hash, MixedCopy>,
    // The native publisher proves these bodies again under the shared GC
    // fence. Keep each source capture alive while we wait for that fence.
    retained: Vec<RetainedRead>,
}

pub(super) struct MixedCopy {
    pub(super) recipe: MDBFileInfo,
    pub(super) file_hash: Hash,
    pub(super) layout: StoreLayout<Store>,
    pub(super) catalog: Arc<PointerCatalog>,
    pub(super) pin: Arc<ReadRetentionPin>,
}

impl Resolved {
    fn add(&mut self, catalog: &PointerCatalog, identity: &FileIdentity) -> bool {
        let Some(file) = catalog
            .files()
            .get(&hub::xet_hash(&identity.hash))
            .filter(|file| file.size() == identity.size)
        else {
            return false;
        };
        let Ok(shard) = xet::file_hash(file.shard_hash()) else {
            return false;
        };
        self.pointers.insert(
            identity.sha256,
            Pointer {
                file_hash: identity.hash,
                size: identity.size,
                shard_hint: Some(shard.into()),
            },
        );
        true
    }

    async fn add_shared(
        &mut self,
        source: &Repository,
        catalog: &Arc<PointerCatalog>,
        identity: FileIdentity,
        pin: &Arc<ReadRetentionPin>,
    ) -> Result<(), HubError> {
        let hash = hub::xet_hash(&identity.hash);
        let file = catalog
            .files()
            .get(&hash)
            .filter(|file| file.size() == identity.size)
            .ok_or_else(missing)?;
        let shard = catalog
            .shards()
            .get(file.shard_hash())
            .ok_or_else(missing)?;
        let recipe = read_recipe(&source.layout, file, shard, identity).await?;
        pin.ensure_valid().map_err(dedup::index_error)?;
        if !covers_shard(&recipe, shard, catalog) {
            // A destination writer can ask the dedup endpoint for published
            // chunks. Repack the selected bytes before exposing any shared xorb.
            self.mixed.insert(
                identity.sha256,
                MixedCopy {
                    recipe,
                    file_hash: identity.hash,
                    layout: source.layout.clone(),
                    catalog: Arc::clone(catalog),
                    pin: Arc::clone(pin),
                },
            );
            return Ok(());
        }
        if !self.add(catalog, &identity) {
            return Err(missing());
        }
        self.shared
            .insert_file(hash, file.clone())
            .map_err(HubError::content)?;
        self.shared
            .insert_shard(file.shard_hash(), shard.clone())
            .map_err(HubError::content)?;
        for hash in shard.xorb_hashes() {
            let entry = catalog.xorbs().get(hash).ok_or_else(missing)?;
            self.shared
                .insert_xorb(hash, entry.clone())
                .map_err(HubError::content)?;
        }
        Ok(())
    }
}

async fn read_recipe(
    layout: &StoreLayout<Store>,
    file: &FileCatalogEntry,
    shard: &ShardCatalogEntry,
    identity: FileIdentity,
) -> Result<MDBFileInfo, HubError> {
    let hash = xet::file_hash(file.shard_hash())?;
    let length = shard.encoded_size();
    let (body, _) = layout
        .store()
        .get_with_etag_bounded(
            &layout.shard_path(&hash),
            length.min(MAX_PUSH_SHARD_SIZE_BYTES),
        )
        .await
        .map_err(HubError::storage)?;
    tokio::task::spawn_blocking(move || {
        if body.len() as u64 != length || compute_data_hash(&body) != hash {
            return Err(HubError::internal(
                "The copy source shard failed integrity verification",
            ));
        }
        ShardReader::from_bytes(body, hash)
            .get_file_info(&MerkleHash::from(identity.hash))
            .map_err(HubError::corrupt)?
            .filter(|recipe| recipe.file_size() == identity.size)
            .ok_or_else(missing)
    })
    .await
    .map_err(dedup::index_error)?
}

fn covers_shard(recipe: &MDBFileInfo, shard: &ShardCatalogEntry, catalog: &PointerCatalog) -> bool {
    let mut ranges: BTreeMap<_, Vec<_>> = BTreeMap::new();
    for segment in &recipe.segments {
        ranges
            .entry(segment.xorb_hash.hex())
            .or_default()
            .push((segment.chunk_index_start, segment.chunk_index_end));
    }
    ranges.len() == shard.xorb_hashes().len()
        && shard.xorb_hashes().iter().all(|hash| {
            let Some(entry) = catalog.xorbs().get(hash) else {
                return false;
            };
            let Some(ranges) = ranges.get_mut(hash) else {
                return false;
            };
            ranges.sort_unstable();
            let chunks = entry.chunks().len();
            let mut covered = 0;
            for &(start, end) in ranges.iter() {
                if start >= end || start > covered || end as usize > chunks {
                    return false;
                }
                covered = covered.max(end);
            }
            covered as usize == chunks
        })
}

/// Resolves stock size-less operations against the same repository or an
/// explicitly staged source. Source read access is checked again at commit.
pub(super) async fn resolve(
    hub: &Hub,
    principal: &Principal,
    target: &Repository,
    hashes: BTreeSet<Hash>,
) -> Result<Resolved, HubError> {
    let mut resolved = Resolved::default();
    if hashes.is_empty() {
        return Ok(resolved);
    }
    if hashes.len() > crate::git::receive::MAX_POINTER_DEPENDENCIES {
        return Err(HubError::bad_request(
            "There are too many copies in this commit",
        ));
    }
    let credential = credential(principal)?;
    let cells = hub.server.cells().ok_or_else(HubError::unavailable)?;
    let _permit =
        read_admission::acquire_metadata(&hub.server).map_err(|_| HubError::unavailable())?;
    let mut batches: BTreeMap<_, Vec<_>> = BTreeMap::new();
    for hash in &hashes {
        batches
            .entry(Partition::for_key(target.id, hash))
            .or_default()
            .push(*hash);
    }
    let copies: Vec<Vec<CopySource>> = stream::iter(dedup::partition_batches(batches))
        .map(|(partition, hashes)| {
            read::<xet_index::StagedCopies, _>(&cells, partition, (credential, hashes))
        })
        .buffer_unordered(8)
        .try_collect()
        .await?;
    let mut by_source: BTreeMap<_, Vec<CopySource>> = BTreeMap::new();
    let mut local = hashes;
    for copy in copies.into_iter().flatten() {
        local.remove(&copy.identity.sha256);
        by_source.entry(copy.repository).or_default().push(copy);
    }
    for (source, copies) in by_source {
        if hub.server.repositories.by_id(source).is_none() {
            super::hydrate_route(&hub.server, source).await?;
        }
        let source = hub
            .server
            .repositories
            .by_id(source)
            .ok_or_else(HubError::repository_not_found)?;
        hub.admit_repository(&principal.clone().with_repository_owner(None), &source)
            .await?;
        same_content_store(&source, target)?;
        if copies.iter().any(|copy| {
            copy.source_epoch != source.ownership_epoch
                || copy.target_epoch != target.ownership_epoch
        }) {
            return Err(missing());
        }
        let (catalog, retained) = source_files(
            hub,
            &source,
            copies.iter().map(|copy| copy.identity.hash).collect(),
        )
        .await?;
        let catalog = Arc::new(catalog);
        let pin = retained.pin().map_err(dedup::index_error)?;
        for copy in copies {
            if source.id == target.id {
                if !resolved.add(&catalog, &copy.identity) {
                    return Err(missing());
                }
            } else {
                resolved
                    .add_shared(&source, &catalog, copy.identity, &pin)
                    .await?;
            }
        }
        resolved.retained.push(retained);
    }
    if !local.is_empty() {
        let local = local.into_iter().collect::<Vec<_>>();
        let batches = Partition::data_partitions(target.id).flat_map(|partition| {
            local
                .chunks(xet_index::CHUNK_BATCH)
                .map(move |hashes| (partition, hashes.to_vec()))
                .collect::<Vec<_>>()
        });
        let candidates: Vec<Vec<FileIdentity>> = stream::iter(batches)
            .map(|(partition, hashes)| read::<xet_index::FilesBySha, _>(&cells, partition, hashes))
            .buffer_unordered(8)
            .try_collect()
            .await?;
        let candidates: Vec<_> = candidates.into_iter().flatten().collect();
        if !candidates.is_empty() {
            let (catalog, retained) = source_files(
                hub,
                target,
                candidates.iter().map(|entry| entry.hash).collect(),
            )
            .await?;
            for candidate in &candidates {
                resolved.add(&catalog, candidate);
            }
            resolved.retained.push(retained);
        }
    }
    Ok(resolved)
}

async fn read<Q: crate::cells::application::Read<Output = Vec<T>>, T>(
    cells: &CellClient,
    partition: Partition,
    input: Q::Input,
) -> Result<Vec<T>, HubError> {
    match cells
        .query::<Q>(Address::XetIndex(partition), None, input)
        .await
    {
        Ok(result) => Ok(result.output),
        Err(CellError::NotInitialized) => Ok(Vec::new()),
        Err(error) => Err(dedup::index_error(error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crab_metadata::capsule_protocol::{XorbCatalogEntry, XorbChunkEntry};
    use crab_xet::shard::{FileDataSequenceEntry, FileDataSequenceHeader};

    #[test]
    fn sharing_requires_every_chunk_in_the_shard_to_belong_to_the_file() {
        let first = MerkleHash::from([1; 32]);
        let sibling = MerkleHash::from([2; 32]);
        let mut catalog = PointerCatalog::new();
        for hash in [first, sibling] {
            catalog
                .insert_xorb(
                    hash.hex(),
                    XorbCatalogEntry::new(
                        16,
                        "a".repeat(64),
                        vec![XorbChunkEntry::new(hash.hex(), 1); 3],
                    ),
                )
                .unwrap();
        }
        let own = ShardCatalogEntry::new(16, vec![first.hex()]);
        let mixed = ShardCatalogEntry::new(16, vec![first.hex(), sibling.hex()]);
        let recipe = |segments| MDBFileInfo {
            metadata: FileDataSequenceHeader::new(first, 2, false, false),
            segments,
            verification: vec![],
            metadata_ext: None,
        };
        let full = recipe(vec![
            FileDataSequenceEntry::new(first, 1, 0, 1),
            FileDataSequenceEntry::new(first, 2, 1, 3),
        ]);
        let missing_middle = recipe(vec![
            FileDataSequenceEntry::new(first, 1, 0, 1),
            FileDataSequenceEntry::new(first, 1, 2, 3),
        ]);
        assert!(covers_shard(&full, &own, &catalog));
        assert!(!covers_shard(&full, &mixed, &catalog));
        assert!(!covers_shard(&missing_middle, &own, &catalog));
    }
}
