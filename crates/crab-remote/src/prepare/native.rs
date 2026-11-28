//! Native Crab content preparation shared by every publisher.
//!
//! Files are chunked into xorbs and described by shards on local scratch
//! storage, then validated as [`PreparedContent`] that a publication attaches
//! to its Git pointers. The SDK prepares edits and local pushes this way, and
//! crab-server prepares S3 writes that replace Crab stored files.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use super::{ContentArtifact, ContentFile, Error, PreparedContent, Result};

/// A file to chunk from local bytes.
pub struct HydratedSource {
    pub path: PathBuf,
    /// An open descriptor for `path`, read instead of reopening it.
    pub descriptor: Option<std::fs::File>,
    pub size: u64,
    /// The committed file hash the bytes must reproduce, when one exists.
    pub expected_hash: Option<[u8; 32]>,
}

/// A file a local staging plan has already chunked into prepared xorbs.
#[cfg(feature = "local")]
pub struct StagedSource {
    pub file_hash: crab_xet::hash::MerkleHash,
    pub size: u64,
    pub chunks: Vec<crab_xet::hash::MerkleHash>,
    pub plan: crab_staging::push_plan::FilePushPlan,
    pub staging_root: PathBuf,
}

/// One file to prepare as native Crab content.
pub enum NativeSource {
    Hydrated(HydratedSource),
    #[cfg(feature = "local")]
    Staged(StagedSource),
}

struct StagedFile {
    file_hash: crab_xet::hash::MerkleHash,
    size: u64,
    chunks: Vec<crab_xet::hash::MerkleHash>,
    placements: crab_xet::reconstruction::ChunkPlacementMap,
    dependencies: Vec<Arc<crab_xet::shard::MDBXorbInfo>>,
}

struct NativeArtifact {
    body_hash: [u8; 32],
    size: u64,
    path: PathBuf,
}

/// Chunks `sources` into xorbs and shards below `directory` and returns the
/// validated content with one Crab pointer per source: hydrated sources first,
/// in order, then staged ones.
///
/// `max_bytes` bounds the prepared xorb and shard bytes. The artifacts stay in
/// `directory` until the publication that attaches them uploads them.
pub async fn prepare_native_content(
    sources: &[NativeSource],
    directory: &Path,
    max_bytes: u64,
    cancel: &CancellationToken,
) -> Result<(PreparedContent, Vec<Vec<u8>>)> {
    let staging = crab_staging::StagingArea::open(directory.join("native-staging"))
        .await
        .map_err(staging_error)?;
    let builder = crab_staging::stream::StreamStageXorbBuilder::new(
        1,
        crab_xet::xorb::builder::XorbBuilder::new,
    );
    let mut staged_files = Vec::with_capacity(sources.len());
    let mut xorbs = BTreeMap::<[u8; 32], NativeArtifact>::new();
    for (index, source) in sources.iter().enumerate() {
        #[cfg(feature = "local")]
        let source = match source {
            NativeSource::Hydrated(source) => source,
            NativeSource::Staged(_) => continue,
        };
        #[cfg(not(feature = "local"))]
        let NativeSource::Hydrated(source) = source;
        let repository_path = format!("hydrated-{index}");
        let progress = crab_staging::stream::StreamStageProgress {
            xorb_builder: Some(builder.clone()),
            ..Default::default()
        };
        let result = match &source.descriptor {
            Some(descriptor) => {
                crab_staging::stream::stage_file_streaming_from_descriptor_as(
                    descriptor.try_clone()?,
                    &source.path,
                    directory,
                    Path::new(&repository_path),
                    &staging,
                    progress,
                    cancel,
                )
                .await
            }
            None => {
                crab_staging::stream::stage_file_streaming_as(
                    &source.path,
                    directory,
                    Path::new(&repository_path),
                    &staging,
                    progress,
                    cancel,
                )
                .await
            }
        }
        .map_err(staging_error)?;
        let file_hash = crab_xet::hash::MerkleHash::from(result.file_hash);
        if result.size != source.size
            || source
                .expected_hash
                .is_some_and(|expected| expected != result.file_hash)
        {
            return Err(content(
                "hydrated content differs from its committed Crab pointer",
            ));
        }
        let mut chunks =
            Vec::with_capacity(usize::try_from(result.recipe.chunk_count()).unwrap_or(0));
        let mut occurrence = 0u64;
        while occurrence < result.recipe.chunk_count() {
            let page = staging
                .recipe_page(&result.recipe, occurrence)
                .map_err(staging_error)?;
            if page.chunks.is_empty() || page.start_occurrence != occurrence {
                return Err(content("staged hydrated recipe is incomplete"));
            }
            occurrence = page.next_occurrence();
            chunks.extend(page.chunks.into_iter().map(|chunk| chunk.chunk_hash));
        }
        let mut placements = HashMap::new();
        let mut dependencies = Vec::new();
        for xorb in result.prepared_xorbs {
            let info = crab_xet::shard::xorb_info_from_placements(xorb.hash, &xorb.placements)
                .map_err(Error::ContentFormat)?;
            for placement in &xorb.placements {
                placements
                    .entry(placement.chunk_hash)
                    .or_insert_with(|| placement.clone());
            }
            dependencies.push(Arc::new(info));
            let protocol_hash: [u8; 32] = xorb.hash.into();
            let body_hash = body_hash(&xorb.payload_hash)?;
            let artifact = NativeArtifact {
                body_hash,
                size: xorb.bytes,
                path: crab_staging::push_plan::prepared_xorb_path(staging.root(), &xorb.hash),
            };
            if let Some(existing) = xorbs.insert(protocol_hash, artifact)
                && (existing.body_hash != body_hash || existing.size != xorb.bytes)
            {
                return Err(content("prepared xorb identity collision"));
            }
        }
        staged_files.push(StagedFile {
            file_hash,
            size: result.size,
            chunks,
            placements,
            dependencies,
        });
    }
    staging.close().await.map_err(staging_error)?;

    #[cfg(feature = "local")]
    for source in sources {
        let NativeSource::Staged(source) = source else {
            continue;
        };
        let file_hash = source.plan.file_hash().map_err(staging_error)?;
        if file_hash != source.file_hash
            || source.plan.file_size != source.size
            || source.plan.chunk_count != source.chunks.len() as u64
            || !source.plan.staged_chunk_sequence_verified
        {
            return Err(content(
                "prepared staging plan differs from its committed Crab pointer",
            ));
        }
        let mut placements = HashMap::new();
        let mut dependencies = Vec::new();
        for planned in &source.plan.prepared_xorbs {
            if !planned.upload {
                continue;
            }
            let xorb_hash = planned.hash().map_err(staging_error)?;
            let planned_placements = planned
                .placements
                .iter()
                .map(crab_staging::push_plan::PlannedPlacement::to_placement)
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_err(staging_error)?;
            let info = crab_xet::shard::xorb_info_from_placements(xorb_hash, &planned_placements)
                .map_err(Error::ContentFormat)?;
            for placement in &planned_placements {
                placements
                    .entry(placement.chunk_hash)
                    .or_insert_with(|| placement.clone());
            }
            dependencies.push(Arc::new(info));
            let protocol_hash: [u8; 32] = xorb_hash.into();
            let body_hash = body_hash(&planned.payload_hash)?;
            let artifact = NativeArtifact {
                body_hash,
                size: planned.bytes,
                path: crab_staging::push_plan::prepared_xorb_path(&source.staging_root, &xorb_hash),
            };
            if let Some(existing) = xorbs.insert(protocol_hash, artifact)
                && (existing.body_hash != body_hash || existing.size != planned.bytes)
            {
                return Err(content("prepared xorb identity collision"));
            }
        }
        if source
            .chunks
            .iter()
            .any(|chunk| !placements.contains_key(chunk))
        {
            return Err(content(
                "prepared staging plan does not cover every file chunk",
            ));
        }
        staged_files.push(StagedFile {
            file_hash: source.file_hash,
            size: source.size,
            chunks: source.chunks.clone(),
            placements,
            dependencies,
        });
    }

    let mut session = crab_xet::shard::PushShardSession::new();
    let mut shard_indices = Vec::with_capacity(staged_files.len());
    let mut referenced_xorbs = std::collections::BTreeSet::new();
    for file in &staged_files {
        let info = crab_xet::shard::file_info_from_placements(
            file.file_hash,
            &file.chunks,
            &file.placements,
        )
        .map_err(Error::ContentFormat)?;
        let required = info
            .segments
            .iter()
            .map(|segment| segment.xorb_hash)
            .collect::<std::collections::BTreeSet<_>>();
        referenced_xorbs.extend(required.iter().map(|hash| <[u8; 32]>::from(*hash)));
        let dependencies = file
            .dependencies
            .iter()
            .filter(|dependency| required.contains(&dependency.metadata.xorb_hash))
            .cloned()
            .collect::<Vec<_>>();
        shard_indices.push(
            session
                .add_file_bundle(info, &dependencies)
                .map_err(Error::ContentFormat)?,
        );
    }
    let finalized = session.finalize().map_err(Error::ContentFormat)?;
    let mut shards = Vec::with_capacity(finalized.len());
    let mut shard_hashes = Vec::with_capacity(finalized.len());
    for (index, (bytes, protocol_hash)) in finalized.into_iter().enumerate() {
        let path = directory.join(format!("native-shard-{index}"));
        tokio::fs::write(&path, &bytes).await?;
        let protocol: [u8; 32] = protocol_hash.into();
        shard_hashes.push(protocol);
        shards.push(ContentArtifact::new(
            protocol,
            *blake3::hash(&bytes).as_bytes(),
            bytes.len() as u64,
            path,
        ));
    }
    let mut files = Vec::with_capacity(staged_files.len());
    let mut pointers = Vec::with_capacity(staged_files.len());
    for (file, shard_index) in staged_files.into_iter().zip(shard_indices) {
        let shard_hash = *shard_hashes
            .get(shard_index)
            .ok_or_else(|| content("prepared shard index is missing"))?;
        pointers.push(
            crab_types::pointer::Pointer {
                file_hash: file.file_hash.into(),
                size: file.size,
                shard_hint: Some(shard_hash),
            }
            .serialize(),
        );
        files.push(ContentFile::new(
            file.file_hash.into(),
            file.size,
            shard_hash,
        ));
    }
    let xorbs = xorbs
        .into_iter()
        .filter_map(|(protocol_hash, artifact)| {
            referenced_xorbs.contains(&protocol_hash).then(|| {
                ContentArtifact::new(
                    protocol_hash,
                    artifact.body_hash,
                    artifact.size,
                    artifact.path,
                )
            })
        })
        .collect();
    let content = PreparedContent::new(xorbs, shards, files, max_bytes, cancel).await?;
    Ok((content, pointers))
}

fn body_hash(hex: &str) -> Result<[u8; 32]> {
    blake3::Hash::from_hex(hex)
        .map(|hash| *hash.as_bytes())
        .map_err(|_| content("prepared xorb body hash is invalid"))
}

fn content(reason: &str) -> Error {
    Error::Content(reason.to_owned())
}

fn staging_error(source: crab_staging::StagingError) -> Error {
    if matches!(source, crab_staging::StagingError::Cancelled) {
        Error::Cancelled
    } else {
        Error::Staging(source)
    }
}
