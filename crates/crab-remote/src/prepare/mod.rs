use std::{
    cell::OnceCell,
    collections::{BTreeMap, HashMap},
    io::BufRead,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use bytes::Bytes;
use crab_git::{
    incoming_pack::{
        self, BaseObject, IncomingPack, PreparedPack, ReceiveLimits, ScratchBody, ScratchSpace,
        StoredBase,
    },
    receive_plan::{
        self, GraphLimits, GraphSource, ReceivedGraph, RefPolicy, RefUpdate, RefVisibility,
        ValidatedRefUpdates,
    },
};
use crab_metadata::{
    capsule_protocol::{
        CapturedVisibility, FileCatalogEntry, PointerCatalog, PointerCatalogLookup,
        ShardCatalogEntry, VisibilityReconciliation, XorbCatalogEntry, XorbChunkEntry,
    },
    git_visibility::GitVisibilityEdit,
};
use crab_remote_git::{
    OperationContext, OperationKind, RemoteGitObject, RemoteGitRepository, RepositoryRefs,
};
use gix_hash::ObjectId;
use gix_object::Kind;
use tokio::io::AsyncReadExt;
use tokio_util::sync::CancellationToken;

mod capsule;
mod evidence;
mod history;
mod native;

use evidence::{Described, Known, Tip};
use history::Line;

pub use crab_write::capsule_protocol::PublicationDecision;
pub use history::BranchHistory;
#[cfg(feature = "local")]
pub use native::StagedSource;
pub use native::{HydratedSource, NativeSource, prepare_native_content};

/// Failure while validating and preparing incoming Git objects.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("publication preparation cancelled")]
    Cancelled,
    #[error("{0}")]
    Request(&'static str),
    #[error("prepared content rejected: {0}")]
    Content(String),
    #[error("prepared content is corrupt")]
    ContentFormat(#[source] crab_xet::error::XetError),
    #[error("content staging failed")]
    Staging(#[source] crab_staging::StagingError),
    #[error("protected publication plan encoding failed")]
    Serialization(#[source] serde_json::Error),
    #[error("incoming pack rejected")]
    Pack(#[from] incoming_pack::IncomingPackError),
    #[error("incoming graph rejected")]
    Graph(#[from] receive_plan::ReceivePlanError),
    #[error("pack preparation failed")]
    Prepare(#[from] incoming_pack::PreparePackError),
    #[error("preparation I/O failed")]
    Io(#[from] std::io::Error),
    #[error("publication content dependency rejected")]
    Dependency(#[source] Box<crab_read::dependency_proof::DependencyProofError>),
    #[error("capsule repository view failed")]
    CapsuleRead(#[from] crab_read::ReadError),
    #[error("publication commitment failed")]
    Write(#[from] crab_write::WriteError),
    #[error("publication artifact storage failed")]
    Storage(#[from] crab_storage::StorageError),
    #[error("publication artifact metadata failed")]
    Metadata(#[from] crab_metadata::error::MetadataError),
    #[error("preparation worker failed")]
    Worker(#[from] tokio::task::JoinError),
    #[error("remote lookup failed")]
    Remote(#[from] crab_remote_git::Error),
    #[error("preparation and reader cleanup failed")]
    Close {
        #[source]
        operation: Box<Error>,
        close: crab_remote_git::Error,
    },
}

/// Caller-selected receive bounds and per-ref policy.
pub struct Options<P> {
    pub layout: crab_storage::StoreLayout<crab_storage::Store>,
    pub graph: GraphLimits,
    pub pack: ReceiveLimits,
    pub policy: P,
    /// Inspect this tip's changed paths even if it already has a visibility proof.
    pub inspect_visible_tip: Option<ObjectId>,
    pub subtree: Option<receive_plan::SubtreeObserver>,
    /// Report whether this branch keeps the directory.
    pub watched_directory: Option<receive_plan::WatchedDirectory>,
    /// Refs to create at a previous tip on rewrite or deletion, keyed by
    /// the created name and pointing to the original branch or tag name.
    ///
    /// Every created ref stores the complete object list of its history, so
    /// the plan adds none for a branch that still reaches its previous commit.
    pub retained_tips: BTreeMap<String, String>,
    /// Let evidence build on another ref's current tip instead of copying its closure.
    ///
    /// Only [`CapsuleArtifacts::commit_logged`] publishes such evidence. Its log must
    /// reject a push after the other ref moved, and [`CapsuleArtifacts::lenders`]
    /// names those refs. Refs of one push build on each other in any case, because
    /// they move together.
    pub borrow_closures: bool,
    /// What [`Prepared::take_history`] returned last for this repository. It only
    /// makes the plan cheaper.
    pub history: Option<Arc<BranchHistory>>,
}

/// Validated ref edits and immutable pack/visibility preparation.
pub struct Prepared {
    repository: RemoteGitRepository,
    layout: crab_storage::StoreLayout<crab_storage::Store>,
    plan: ValidatedRefUpdates,
    visibility: BTreeMap<String, GitVisibilityEdit>,
    lenders: BTreeMap<String, String>,
    history: Option<Arc<BranchHistory>>,
    pack: Option<PreparedPack>,
    content: Option<PreparedContent>,
    updates: Vec<RefUpdate>,
    captured_literals: BTreeMap<String, u64>,
    literal_intent: PointerCatalog,
    managed_blobs: std::collections::BTreeSet<ObjectId>,
    visible_candidates: std::collections::BTreeSet<ObjectId>,
}

/// One immutable content artifact prepared on local scratch storage.
#[derive(Clone, Debug)]
pub struct ContentArtifact {
    pub(crate) protocol_hash: [u8; 32],
    pub(crate) body_hash: [u8; 32],
    size: u64,
    path: PathBuf,
}

impl ContentArtifact {
    /// Bind a local artifact to both its protocol identity and exact body.
    #[must_use]
    pub fn new(protocol_hash: [u8; 32], body_hash: [u8; 32], size: u64, path: PathBuf) -> Self {
        Self {
            protocol_hash,
            body_hash,
            size,
            path,
        }
    }

    #[must_use]
    pub const fn protocol_hash(&self) -> &[u8; 32] {
        &self.protocol_hash
    }

    #[must_use]
    pub const fn body_hash(&self) -> &[u8; 32] {
        &self.body_hash
    }

    #[must_use]
    pub const fn size(&self) -> u64 {
        self.size
    }

    // Scratch ownership does not freeze file bytes. Revalidate the inspected
    // identity with a bounded read before publishing content or its receipt.
    async fn read_verified(&self, maximum: u64, cancel: &CancellationToken) -> Result<Bytes> {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if self.size > maximum {
            return Err(Error::Content(
                "prepared artifact exceeds its byte limit".to_owned(),
            ));
        }
        let mut bytes = Vec::new();
        tokio::fs::File::open(&self.path)
            .await?
            .take(self.size + 1)
            .read_to_end(&mut bytes)
            .await?;
        let bytes = Bytes::from(bytes);
        let size = self.size;
        let hash = self.body_hash;
        let bytes = tokio::task::spawn_blocking(move || {
            if bytes.len() as u64 != size || blake3::hash(&bytes).as_bytes() != &hash {
                return Err(Error::Content(
                    "prepared artifact changed after inspection".to_owned(),
                ));
            }
            Ok(bytes)
        })
        .await??;
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        Ok(bytes)
    }
}

/// One Crab pointer supplied by a prepared reconstruction shard.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContentFile {
    pub(crate) file_hash: [u8; 32],
    pub(crate) size: u64,
    shard_hash: [u8; 32],
    pointer_blobs: BTreeMap<ObjectId, u64>,
}

impl ContentFile {
    #[must_use]
    pub const fn new(file_hash: [u8; 32], size: u64, shard_hash: [u8; 32]) -> Self {
        Self {
            file_hash,
            size,
            shard_hash,
            pointer_blobs: BTreeMap::new(),
        }
    }

    /// Return claimed exact Git encodings; attachment verifies them against the plan.
    #[must_use]
    pub fn pointer_blobs(&self) -> &BTreeMap<ObjectId, u64> {
        &self.pointer_blobs
    }

    #[must_use]
    pub const fn file_hash(&self) -> &[u8; 32] {
        &self.file_hash
    }

    #[must_use]
    pub const fn size(&self) -> u64 {
        self.size
    }

    #[must_use]
    pub const fn shard_hash(&self) -> &[u8; 32] {
        &self.shard_hash
    }
}

fn validate_pointer_blob_claims(files: &[ContentFile]) -> Result<()> {
    let mut seen = std::collections::BTreeSet::new();
    for file in files {
        if file.pointer_blobs.is_empty()
            || file.pointer_blobs.iter().any(|(oid, size)| {
                oid.as_bytes().len() != 20
                    || !(1..=crab_types::pointer::MAX_POINTER_SIZE as u64).contains(size)
                    || !seen.insert(*oid)
            })
        {
            return Err(Error::Content(
                "prepared Git pointer associations are empty or invalid".into(),
            ));
        }
    }
    Ok(())
}

/// Native Crab artifacts that must become durable before their Git pointers.
#[derive(Clone)]
pub struct PreparedContent {
    pub(crate) xorbs: Vec<ContentArtifact>,
    pub(crate) shards: Vec<ContentArtifact>,
    pub(crate) files: Vec<ContentFile>,
    pub(crate) lfs: Vec<ContentArtifact>,
    catalog: PointerCatalog,
    reused: PointerCatalog,
}

impl PreparedContent {
    /// Validate local xorb and shard bodies and their complete pointer coverage.
    pub async fn new(
        xorbs: Vec<ContentArtifact>,
        shards: Vec<ContentArtifact>,
        files: Vec<ContentFile>,
        maximum_artifact_bytes: u64,
        cancel: &CancellationToken,
    ) -> Result<Self> {
        if files.is_empty() || shards.is_empty() {
            return Err(Error::Content(
                "content artifact set is incomplete".to_owned(),
            ));
        }
        let total_artifact_bytes = xorbs
            .iter()
            .chain(&shards)
            .try_fold(0u64, |total, artifact| total.checked_add(artifact.size))
            .ok_or_else(|| Error::Content("content artifact size overflow".to_owned()))?;
        if total_artifact_bytes > maximum_artifact_bytes {
            return Err(Error::Content(
                "content artifacts exceed the admitted byte limit".to_owned(),
            ));
        }
        let inspection_cancel = cancel.clone();
        let inspection_xorbs = xorbs.clone();
        let inspected = tokio::task::spawn_blocking(move || {
            let mut seen = std::collections::BTreeSet::new();
            let mut inspected_by_hash = BTreeMap::new();
            for artifact in &inspection_xorbs {
                if artifact.size == 0 || !seen.insert(artifact.protocol_hash) {
                    return Err(Error::Content("xorb identity is invalid".to_owned()));
                }
                let inspected = crab_xet::xorb::parser::inspect_file(
                    &artifact.path,
                    maximum_artifact_bytes,
                    || inspection_cancel.is_cancelled(),
                )
                .map_err(|error| match error {
                    crab_xet::error::XetError::ShardReplayIo { source, .. } => Error::Io(source),
                    _ if inspection_cancel.is_cancelled() => Error::Cancelled,
                    error => Error::ContentFormat(error),
                })?;
                if <[u8; 32]>::from(inspected.hash) != artifact.protocol_hash
                    || inspected.body_digest != artifact.body_hash
                    || inspected.size != artifact.size
                {
                    return Err(Error::Content("xorb binding changed".to_owned()));
                }
                inspected_by_hash.insert(artifact.protocol_hash, inspected);
            }
            Ok(inspected_by_hash)
        })
        .await??;
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }

        let mut shard_bodies = BTreeMap::new();
        for artifact in &shards {
            if artifact.size == 0
                || artifact.size > maximum_artifact_bytes
                || artifact.size > crab_xet::shard::MAX_PUSH_SHARD_SIZE_BYTES
                || shard_bodies.contains_key(&artifact.protocol_hash)
            {
                return Err(Error::Content("shard identity is invalid".to_owned()));
            }
            let bytes = artifact
                .read_verified(crab_xet::shard::MAX_PUSH_SHARD_SIZE_BYTES, cancel)
                .await?;
            if <[u8; 32]>::from(crab_xet::hash::compute_data_hash(&bytes)) != artifact.protocol_hash
            {
                return Err(Error::Content("shard binding changed".to_owned()));
            }
            shard_bodies.insert(artifact.protocol_hash, bytes);
        }
        let mut seen_files = std::collections::BTreeSet::new();
        let mut used_shards = std::collections::BTreeSet::new();
        let mut used_xorbs = std::collections::BTreeSet::new();
        let mut shard_xorbs = BTreeMap::<[u8; 32], std::collections::BTreeSet<[u8; 32]>>::new();
        for file in &files {
            if !seen_files.insert(file.file_hash) {
                return Err(Error::Content("content file is duplicated".to_owned()));
            }
            let bytes = shard_bodies
                .get(&file.shard_hash)
                .ok_or_else(|| Error::Content("content shard is missing".to_owned()))?;
            used_shards.insert(file.shard_hash);
            let reader = crab_xet::shard::ShardReader::from_bytes(
                bytes.clone(),
                crab_xet::hash::MerkleHash::from(file.shard_hash),
            );
            let info = reader
                .get_file_info(&crab_xet::hash::MerkleHash::from(file.file_hash))
                .map_err(Error::ContentFormat)?
                .ok_or_else(|| Error::Content("shard does not contain its file".to_owned()))?;
            let covered = info.segments.iter().try_fold(0u64, |total, segment| {
                total.checked_add(u64::from(segment.unpacked_segment_bytes))
            });
            if covered != Some(file.size) {
                return Err(Error::Content(format!(
                    "shard file {} covers {covered:?} bytes, expected {}",
                    crab_xet::hash::MerkleHash::from(file.file_hash).hex(),
                    file.size
                )));
            }
            let mut dependencies = Vec::new();
            for segment in &info.segments {
                let hash: [u8; 32] = segment.xorb_hash.into();
                let expected = inspected
                    .get(&hash)
                    .ok_or_else(|| Error::Content("shard xorb is missing".to_owned()))?;
                used_xorbs.insert(hash);
                shard_xorbs.entry(file.shard_hash).or_default().insert(hash);
                let dependency = reader
                    .get_xorb_info(&segment.xorb_hash)
                    .map_err(Error::ContentFormat)?
                    .ok_or_else(|| Error::Content("shard xorb metadata is missing".to_owned()))?;
                let mut offset = 0u32;
                if dependency.chunks.len() != expected.chunks.len()
                    || dependency
                        .chunks
                        .iter()
                        .zip(&expected.chunks)
                        .any(|(actual, expected)| {
                            let matches = actual.chunk_hash == expected.hash
                                && actual.unpacked_segment_bytes == expected.uncompressed_len
                                && actual.chunk_byte_range_start == offset;
                            offset = offset.saturating_add(expected.uncompressed_len);
                            !matches
                        })
                {
                    return Err(Error::Content("shard xorb metadata changed".to_owned()));
                }
                if !dependencies
                    .iter()
                    .any(|known: &crab_xet::shard::MDBXorbInfo| {
                        known.metadata.xorb_hash == dependency.metadata.xorb_hash
                    })
                {
                    dependencies.push(dependency);
                }
            }
            crab_xet::shard::validate_file_bundle(&info, &dependencies)
                .map_err(Error::ContentFormat)?;
        }
        if used_shards.len() != shards.len() || used_xorbs.len() != xorbs.len() {
            return Err(Error::Content(
                "content contains unused artifacts".to_owned(),
            ));
        }
        let mut catalog = PointerCatalog::new();
        for artifact in &xorbs {
            let inspected = inspected
                .get(&artifact.protocol_hash)
                .ok_or_else(|| Error::Content("inspected xorb disappeared".to_owned()))?;
            catalog.insert_xorb(
                crab_xet::hash::MerkleHash::from(artifact.protocol_hash).hex(),
                XorbCatalogEntry::new(
                    artifact.size,
                    blake3::Hash::from_bytes(artifact.body_hash)
                        .to_hex()
                        .to_string(),
                    inspected
                        .chunks
                        .iter()
                        .map(|chunk| XorbChunkEntry::new(chunk.hash.hex(), chunk.uncompressed_len))
                        .collect(),
                ),
            )?;
        }
        for artifact in &shards {
            let mut dependencies = shard_xorbs
                .remove(&artifact.protocol_hash)
                .unwrap_or_default()
                .into_iter()
                .map(|hash| crab_xet::hash::MerkleHash::from(hash).hex())
                .collect::<Vec<_>>();
            // Catalog closures use serialized identity order; Xet's word-ordered
            // hex does not preserve the raw digest-byte order of the set above.
            dependencies.sort_unstable();
            catalog.insert_shard(
                crab_xet::hash::MerkleHash::from(artifact.protocol_hash).hex(),
                ShardCatalogEntry::new(artifact.size, dependencies),
            )?;
        }
        for file in &files {
            catalog.insert_file(
                crab_xet::hash::MerkleHash::from(file.file_hash).hex(),
                FileCatalogEntry::new(
                    file.size,
                    crab_xet::hash::MerkleHash::from(file.shard_hash).hex(),
                ),
            )?;
        }
        catalog.encode()?;
        Ok(Self {
            xorbs,
            shards,
            files,
            lfs: Vec::new(),
            catalog,
            reused: PointerCatalog::new(),
        })
    }

    /// Bind alternative pointer encodings discovered by a local Git producer.
    ///
    /// Claims cover each prepared file and do not change its verified payload
    /// recipe. `Prepared::attach_content` must still match every claim against
    /// actual admitted Git plan bytes before it can exclude a dependency.
    pub fn with_pointer_blobs(
        mut self,
        mut blobs: BTreeMap<[u8; 32], BTreeMap<ObjectId, u64>>,
    ) -> Result<Self> {
        for file in &mut self.files {
            file.pointer_blobs = blobs.remove(&file.file_hash).ok_or_else(|| {
                Error::Content("prepared file has no Git pointer association".into())
            })?;
        }
        if !blobs.is_empty() {
            return Err(Error::Content(
                "Git pointer association has no prepared file".into(),
            ));
        }
        validate_pointer_blob_claims(&self.files)?;
        Ok(self)
    }

    /// Add already published native files from an authorized shared content namespace.
    ///
    /// Callers must select the permitted source files. Publication selects the
    /// actual incoming Git dependencies again and verifies their origin bodies.
    pub fn with_shared_files(prepared: Option<Self>, reused: PointerCatalog) -> Result<Self> {
        if !reused.literals().is_empty() {
            return Err(Error::Request(
                "Shared files cannot introduce literal Git intent",
            ));
        }
        let mut prepared = prepared.unwrap_or_else(|| Self {
            xorbs: Vec::new(),
            shards: Vec::new(),
            files: Vec::new(),
            lfs: Vec::new(),
            catalog: PointerCatalog::new(),
            reused: PointerCatalog::new(),
        });
        prepared.reused.apply(&reused)?;
        Ok(prepared)
    }

    /// Prepare LFS payloads without introducing a Crab catalog delta.
    pub fn from_lfs(objects: Vec<ContentArtifact>, maximum_artifact_bytes: u64) -> Result<Self> {
        Self {
            xorbs: Vec::new(),
            shards: Vec::new(),
            files: Vec::new(),
            lfs: Vec::new(),
            catalog: PointerCatalog::new(),
            reused: PointerCatalog::new(),
        }
        .with_lfs(objects, maximum_artifact_bytes)
    }

    /// Bind verified LFS snapshots within the same total artifact budget.
    ///
    /// LFS protocol hashes are SHA-256 OIDs; body hashes bind the exact recovery
    /// bytes with Blake3. Publication independently checks SHA-256 and size.
    pub fn with_lfs(
        mut self,
        objects: Vec<ContentArtifact>,
        maximum_artifact_bytes: u64,
    ) -> Result<Self> {
        let mut identities = std::collections::BTreeSet::new();
        if !self.lfs.is_empty()
            || objects.is_empty()
            || objects
                .iter()
                .any(|object| !identities.insert(object.protocol_hash))
        {
            return Err(Error::Request(
                "prepared LFS identities are empty or duplicated",
            ));
        }
        let total = self
            .xorbs
            .iter()
            .chain(&self.shards)
            .chain(&objects)
            .try_fold(0u64, |total, object| total.checked_add(object.size));
        if total.is_none_or(|total| total > maximum_artifact_bytes) {
            return Err(Error::Dependency(Box::new(
                crab_read::dependency_proof::DependencyProofError::Limit("prepared artifact bytes"),
            )));
        }
        self.lfs = objects;
        Ok(self)
    }

    /// Return LFS payload snapshots bound to this publication.
    #[must_use]
    pub fn lfs(&self) -> &[ContentArtifact] {
        &self.lfs
    }

    #[must_use]
    pub fn xorbs(&self) -> &[ContentArtifact] {
        &self.xorbs
    }

    #[must_use]
    pub fn shards(&self) -> &[ContentArtifact] {
        &self.shards
    }

    #[must_use]
    pub fn files(&self) -> &[ContentFile] {
        &self.files
    }

    /// Return the complete authenticated catalog for these prepared artifacts.
    #[must_use]
    pub fn pointer_catalog(&self) -> &PointerCatalog {
        &self.catalog
    }
}

/// Durable identity of a normalized pack staged before ref publication.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackBinding {
    pack_id: String,
    size: u64,
}

impl PackBinding {
    /// Return the Blake3 identity of the normalized Git pack.
    #[must_use]
    pub fn pack_id(&self) -> &str {
        &self.pack_id
    }

    /// Return the complete pack size, including its Git SHA-1 trailer.
    #[must_use]
    pub const fn size(&self) -> u64 {
        self.size
    }
}

/// Uploaded capsule-protocol artifacts ready for per-ref publication.
pub struct CapsuleArtifacts {
    layout: crab_storage::StoreLayout<crab_storage::Store>,
    base: crab_metadata::capsule_protocol::RootSnapshot,
    edits: Vec<crab_metadata::capsule_protocol::CapsuleRefEdit>,
    packs: Vec<crab_metadata::capsule_protocol::CapsuleGitPack>,
    sections: Vec<crab_metadata::capsule_protocol::CapsuleSection>,
    pointer_delta: PointerCatalog,
    origins: HashMap<crab_xet::hash::MerkleHash, crab_metadata::receipts::OriginReceipt>,
    attempt: Option<crab_metadata::capsule_protocol::CapsuleTransaction>,
    changes_namespace: bool,
    /// The other ref whose current tip the evidence of an edited ref builds on.
    lenders: BTreeMap<String, String>,
}

/// Proven or unresolved result after attempting capsule visibility publication.
#[derive(Debug)]
#[must_use]
pub enum CapsuleCommitOutcome {
    Committed {
        transaction_id: String,
    },
    Indeterminate {
        transaction_id: String,
        source: Box<crab_write::WriteError>,
    },
}

impl Prepared {
    /// Inspect the validated ref and content dependency plan.
    #[must_use]
    pub fn plan(&self) -> &ValidatedRefUpdates {
        &self.plan
    }

    /// Take the history of a long branch that this push brought. It holds once the
    /// push commits.
    pub fn take_history(&mut self) -> Option<Arc<BranchHistory>> {
        self.history.take()
    }

    /// Return the normalized pack identity, when this mutation introduces objects.
    #[must_use]
    pub fn pack_binding(&self) -> Option<PackBinding> {
        self.pack.as_ref().map(|pack| PackBinding {
            pack_id: pack.content_hash().to_hex().to_string(),
            size: pack.size(),
        })
    }

    /// Return conservative staged bytes and object count for admission.
    #[must_use]
    pub fn admission_estimate(&self) -> (u64, u64) {
        let mut bytes = 64_u64 * 1024;
        let mut objects = 8u64;
        if let Some(pack) = &self.pack {
            bytes = bytes.saturating_add(pack.size());
            objects = objects.saturating_add(u64::from(pack.object_count()));
        }
        if let Some(content) = &self.content {
            for artifact in content
                .xorbs
                .iter()
                .chain(&content.shards)
                .chain(&content.lfs)
            {
                bytes = bytes.saturating_add(artifact.size);
                objects = objects.saturating_add(1);
            }
            objects = objects.saturating_add(content.files.len() as u64);
        }
        (bytes.max(1), objects.max(1))
    }

    /// Return native content bound to this prepared publication, when present.
    #[must_use]
    pub fn content(&self) -> Option<&PreparedContent> {
        self.content.as_ref()
    }

    /// Return explicit new ordinary-Git intent included in this prepared mutation.
    #[must_use]
    pub fn literal_catalog(&self) -> &PointerCatalog {
        &self.literal_intent
    }

    /// Admit explicit ordinary-Git pointer-shaped bytes against this exact plan.
    ///
    /// Existing literal evidence must agree. New evidence requires a verified
    /// native-shaped Git dependency, no managed attribute occurrence, and no
    /// ambiguous destination-visible prior use. No upload or ref changes occur.
    pub fn attach_literal_blobs(mut self, rows: &BTreeMap<String, u64>) -> Result<Self> {
        let verified = self
            .plan
            .pointers()
            .iter()
            .filter(|dependency| matches!(dependency.pointer, crab_git::PointerKind::Crab(_)))
            .map(|dependency| (dependency.blob, dependency.git_size))
            .collect();
        let prepared = self
            .content
            .iter()
            .flat_map(|content| {
                content
                    .files
                    .iter()
                    .flat_map(|file| file.pointer_blobs.keys().copied())
            })
            .collect();
        crab_git::pointer_intent::admit_literals(
            rows,
            &verified,
            &self.captured_literals,
            &self.managed_blobs,
            &self.visible_candidates,
            &prepared,
        )
        .map_err(|source| Error::Request(source.reason()))?;
        for (oid, size) in rows {
            self.literal_intent.insert_literal(oid.clone(), *size)?;
        }
        Ok(self)
    }

    /// Bind locally validated Crab and LFS content to pointer dependencies.
    ///
    /// A push that stores no object brings only commits that the repository has. These
    /// got their content when they were pushed first, so this leaves it out.
    pub fn attach_content(mut self, content: PreparedContent) -> Result<Self> {
        validate_pointer_blob_claims(&content.files)?;
        if self.pack.is_none() {
            return Ok(self);
        }
        let files = content
            .files
            .iter()
            .flat_map(|file| {
                file.pointer_blobs
                    .iter()
                    .map(move |(oid, size)| (*oid, (file, *size)))
            })
            .collect::<BTreeMap<_, _>>();
        if files.keys().any(|oid| {
            self.captured_literals.contains_key(&oid.to_string())
                || self
                    .literal_intent
                    .literals()
                    .contains_key(&oid.to_string())
        }) {
            return Err(Error::Request(
                "literal Git blob cannot bind prepared native content",
            ));
        }
        let mut used = std::collections::BTreeSet::new();
        for dependency in self.plan.pointers() {
            let Some((file, git_size)) = files.get(&dependency.blob) else {
                continue;
            };
            let crab_git::PointerKind::Crab(pointer) = &dependency.pointer else {
                return Err(Error::Request(
                    "prepared Git association is not a native pointer",
                ));
            };
            // Hints are encoded in the exact Git OID but never select authority;
            // regrouping verified content may assign a different canonical shard.
            if dependency.git_size != *git_size
                || pointer.file_hash != file.file_hash
                || pointer.size != file.size
            {
                return Err(Error::Request(
                    "prepared content does not match its exact Git pointer",
                ));
            }
            used.insert(dependency.blob);
        }
        if used.len() != files.len() {
            return Err(Error::Request(
                "prepared Git pointer association is not reachable from the ref update",
            ));
        }
        let lfs = content
            .lfs
            .iter()
            .map(|object| (object.protocol_hash, object.size))
            .collect::<BTreeMap<_, _>>();
        let mut used = std::collections::BTreeSet::new();
        for dependency in self.plan.pointers() {
            let crab_git::pointer_detect::PointerKind::Lfs(pointer) = &dependency.pointer else {
                continue;
            };
            if let Some(size) = lfs.get(&pointer.oid) {
                if *size != pointer.size {
                    return Err(Error::Request(
                        "prepared LFS size differs from its Git pointer",
                    ));
                }
                used.insert(pointer.oid);
            }
        }
        if used.len() != lfs.len() {
            return Err(Error::Request(
                "prepared LFS object is not reachable from the ref update",
            ));
        }
        self.content = Some(content);
        Ok(self)
    }

    /// Rebind writes to a protected staging store over the same validated reader.
    pub fn with_staging_layout(
        mut self,
        layout: crab_storage::StoreLayout<crab_storage::Store>,
    ) -> Result<Self> {
        if self.layout.repo_prefix() != layout.repo_prefix()
            || self.layout.global_prefix() != layout.global_prefix()
            || self.layout.store().target_identity() != layout.store().target_identity()
            || self.layout.store().bucket_identity() != layout.store().bucket_identity()
        {
            return Err(Error::Request(
                "protected staging layout differs from the validated repository",
            ));
        }
        if layout.store().staging_write_prefix().is_none() {
            return Err(Error::Request(
                "protected publication requires a staging-write store",
            ));
        }
        self.layout = layout;
        Ok(self)
    }

    /// Stage the normalized pack under one durable native capsule recovery root.
    ///
    /// This creates no ref, journal, visibility, or manifest entry. It makes a
    /// prepared mutation recoverable after its private scratch files disappear.
    /// The caller must first admit the same captured destination root's current
    /// write format; this low-level artifact owner carries no root authority.
    pub async fn stage_recovery_artifacts(
        &self,
        plan_id: &str,
        cancel: &CancellationToken,
    ) -> Result<Option<PackBinding>> {
        if plan_id.len() != 64
            || !plan_id
                .bytes()
                .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
        {
            return Err(Error::Request("invalid recovery plan identity"));
        }
        if let Some(content) = &self.content {
            for object in &content.lfs {
                let oid = crab_git::lfs_pointer::hex_encode(&object.protocol_hash);
                let path = self.layout.capsule_plan_recovery_lfs_path(plan_id, &oid);
                // S3 multipart completion needs a part. Empty LFS payloads use
                // the same verified bytes through one ordinary object write.
                if object.size == 0 {
                    self.layout
                        .store()
                        .put(&path, object.read_verified(0, cancel).await?)
                        .await?;
                    continue;
                }
                self.layout
                    .store()
                    .put_multipart_file_retry(
                        &path,
                        &object.path,
                        object.size,
                        object.body_hash,
                        8 * 1024 * 1024,
                        cancel,
                        None,
                    )
                    .await?;
            }
            for xorb in &content.xorbs {
                self.layout
                    .store()
                    .put_multipart_file_retry(
                        &self.layout.capsule_plan_recovery_xorb_path(
                            plan_id,
                            &crab_xet::hash::MerkleHash::from(xorb.protocol_hash),
                        ),
                        &xorb.path,
                        xorb.size,
                        xorb.body_hash,
                        8 * 1024 * 1024,
                        cancel,
                        None,
                    )
                    .await?;
            }
            for shard in &content.shards {
                self.layout
                    .store()
                    .put_multipart_file_retry(
                        &self.layout.capsule_plan_recovery_shard_path(
                            plan_id,
                            &crab_xet::hash::MerkleHash::from(shard.protocol_hash),
                        ),
                        &shard.path,
                        shard.size,
                        shard.body_hash,
                        8 * 1024 * 1024,
                        cancel,
                        None,
                    )
                    .await?;
            }
        }
        let Some(pack) = &self.pack else {
            return Ok(None);
        };
        let binding = self
            .pack_binding()
            .ok_or(Error::Request("prepared pack identity disappeared"))?;
        let store = self.layout.store();
        let path = self.layout.capsule_plan_recovery_pack_path(plan_id);
        let part_size = 8 * 1024 * 1024;
        match pack.body() {
            ScratchBody::Memory(bytes) => {
                store
                    .put_multipart_retry(&path, bytes.clone(), part_size, cancel, None)
                    .await?;
            }
            ScratchBody::File(file) => {
                let hash = *pack.content_hash().as_bytes();
                store
                    .put_multipart_file_retry(
                        &path,
                        file,
                        binding.size(),
                        hash,
                        part_size,
                        cancel,
                        None,
                    )
                    .await?;
            }
        }
        Ok(Some(binding))
    }

    async fn upload_lfs(&self, cancel: &CancellationToken) -> Result<()> {
        let Some(content) = &self.content else {
            return Ok(());
        };
        let store =
            crab_lfs::LfsObjectStore::new(self.layout.store().clone(), self.layout.repo_prefix());
        let mut objects = content
            .lfs
            .iter()
            .map(|object| (object.protocol_hash, object))
            .collect::<BTreeMap<_, _>>();
        for dependency in self.plan.pointers() {
            let crab_git::pointer_detect::PointerKind::Lfs(pointer) = &dependency.pointer else {
                continue;
            };
            let Some(object) = objects.remove(&pointer.oid) else {
                continue;
            };
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            // S3/GCS cannot abort a multipart upload on drop. Drain this admitted
            // object through completion or cleanup before honoring cancellation;
            // dropping its future would lose the known session and orphan parts.
            store
                .put_stream_with_size(&object.protocol_hash, Some(object.size), &object.path)
                .await
                .map_err(|source| {
                    Error::Dependency(Box::new(
                        crab_read::dependency_proof::DependencyProofError::Lfs {
                            blob: dependency.blob,
                            source,
                        },
                    ))
                })?;
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
        }
        Ok(())
    }
}

pub(crate) type Result<T> = std::result::Result<T, Error>;

/// Objects per visibility question. Each one keeps its pages in memory.
const QUESTION: usize = 64 * 1024;

/// Checkpoint closures that a push asks one by one. A repository can have thousands of
/// refs, so a longer search reads the whole checkpoint instead.
const PAGED_CLOSURES: usize = 64;

/// Runs storage reads from the blocking worker that prepares a push.
struct Reads<'a> {
    handle: tokio::runtime::Handle,
    cancel: &'a CancellationToken,
}

impl Reads<'_> {
    /// Finish one visibility read unless the push is cancelled.
    fn wait<T>(&self, read: impl Future<Output = crab_metadata::error::Result<T>>) -> Result<T> {
        self.handle.block_on(async {
            tokio::select! {
                biased;
                () = self.cancel.cancelled() => Err(Error::Cancelled),
                result = read => Ok(result?),
            }
        })
    }
}

/// Objects that a walk reads at once.
const READ_TOGETHER: usize = 256;

/// Single reads after which a walk most likely follows a long history. Its commits lie
/// side by side in a pack, so it then reads the pack in larger steps.
const LONG_WALK: usize = 16;

struct Source<'a> {
    operation: &'a mut OperationContext,
    /// Objects that were read one at a time.
    walked: usize,
    literals: BTreeMap<String, u64>,
    /// Closures of exactly the refs in `base`, and those in `pushed`.
    proof: Arc<CapturedVisibility>,
    /// Each new tip that is planned, and the commit beneath it. Both map to that tip.
    pushed: BTreeMap<ObjectId, Known>,
    /// The last new tip that no known closure was near to, and all that it reaches.
    listed: Option<(ObjectId, Vec<ObjectId>)>,
    missed_recalls: usize,
    base: &'a BTreeMap<String, ObjectId>,
    /// One ref for each tip.
    tips: HashMap<ObjectId, &'a str>,
    refs: &'a RepositoryRefs,
    /// One annotated tag for each object beneath one, once a walk needs them.
    tagged: OnceCell<HashMap<ObjectId, &'a str>>,
    /// Refs that most likely reach what this push builds on.
    likely: Vec<&'a str>,
    /// Whether a ref reaches each object that was asked about.
    visible: HashMap<ObjectId, bool>,
    /// Where the current walk ends. None of them reaches another one.
    priors: Vec<Known>,
    line: Option<Line>,
    inspect_visible_tip: Option<ObjectId>,
    subtree: Option<receive_plan::SubtreeObserver>,
    watched_directory: Option<receive_plan::WatchedDirectory>,
    reads: Reads<'a>,
}

type SourceResult<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

impl Source<'_> {
    /// Answer the remaining questions about closures from memory.
    fn load_checkpoint(&mut self) -> Result<()> {
        let proof = Arc::make_mut(&mut self.proof);
        self.reads.wait(proof.load_checkpoint())
    }

    /// Tell which objects any current ref reaches. Presence in a pack is no answer.
    fn visible(&mut self, oids: &[ObjectId]) -> Result<Vec<bool>> {
        let mut unknown = oids
            .iter()
            .filter(|oid| !self.visible.contains_key(*oid))
            .copied()
            .collect::<Vec<_>>();
        unknown.sort_unstable();
        unknown.dedup();
        if let Some(line) = self.line.as_ref().filter(|line| !line.is_new) {
            // Whatever reaches the newest commit of a line reaches all of them.
            let history = Arc::clone(&line.history);
            let newest = history.newest();
            let is_older = |oid: &ObjectId| *oid != newest && history.place(oid).is_some();
            if unknown.iter().any(is_older) && self.visible(&[newest])? == [true] {
                let (older, others) = unknown.into_iter().partition::<Vec<_>, _>(is_older);
                self.visible
                    .extend(older.into_iter().map(|oid| (oid, true)));
                unknown = others;
                unknown.retain(|oid| *oid != newest);
            }
        }
        for unknown in unknown.chunks(QUESTION) {
            let found = self.find(unknown)?;
            self.visible.extend(unknown.iter().copied().zip(found));
        }
        Ok(oids.iter().map(|oid| self.visible[oid]).collect())
    }

    fn find(&mut self, oids: &[ObjectId]) -> Result<Vec<bool>> {
        let raw = raw(oids)?;
        // New commits continue a tip that they name themselves.
        let tips = oids.iter().filter_map(|oid| self.tips.get(oid));
        let likely = self.likely.iter().chain(tips.take(PAGED_CLOSURES));
        let likely = likely.copied().collect::<Vec<_>>();
        let found = self.proof.find(&raw, &likely, usize::MAX);
        let found = self.reads.wait(found)?.into_iter();
        Ok(found.map(|found| found == Some(true)).collect())
    }

    /// Tell which objects the ref `name` reaches.
    fn in_ref(&self, name: &str, oids: &[ObjectId]) -> Result<Vec<bool>> {
        match self.known(name) {
            Some(known) => self.in_closure(known, oids),
            None => Ok(vec![false; oids.len()]),
        }
    }

    /// Read one object that a ref reaches.
    fn object(&mut self, oid: &ObjectId) -> SourceResult<RemoteGitObject> {
        self.walked += 1;
        if self.walked == LONG_WALK {
            self.operation.read_packs_ahead();
        }
        let read = self.operation.read_object(*oid);
        Ok(self.reads.handle.block_on(read)?)
    }

    /// Read what a received delta builds on, and tell how the repository stores it.
    fn stored_base(
        &mut self,
        oid: &ObjectId,
        outside: &[ObjectId],
    ) -> SourceResult<Option<StoredBase>> {
        if !self.visible.contains_key(oid) {
            // A ref that ends at a commit which the push continues most likely holds
            // the bases too. A question about a base alone would not lead to that ref.
            self.visible(outside)?;
        }
        // A locator hit alone cannot authorize a thin base.
        if self.visible(&[*oid])?.contains(&false) {
            return Ok(None);
        }
        let object = self.object(oid)?;
        Ok(Some(StoredBase {
            object: base_object(&object),
            chain: object.chain.as_deref().map(<[ObjectId]>::to_vec),
        }))
    }
}

fn base_object(object: &RemoteGitObject) -> BaseObject {
    BaseObject {
        kind: object.kind,
        data: object.data.to_vec(),
    }
}

fn raw(oids: &[ObjectId]) -> Result<Vec<[u8; 20]>> {
    oids.iter().map(raw_oid).collect()
}

fn raw_oid(oid: &ObjectId) -> Result<[u8; 20]> {
    oid.as_bytes()
        .try_into()
        .map_err(|_| Error::Request("Git object identity is not SHA-1"))
}

impl GraphSource for Source<'_> {
    fn inspect_visible_tip(&self, oid: &ObjectId) -> bool {
        self.inspect_visible_tip.as_ref() == Some(oid)
    }

    fn subtree(&mut self) -> Option<&mut receive_plan::SubtreeObserver> {
        self.subtree.as_mut()
    }

    fn watched_directory(&self) -> Option<&receive_plan::WatchedDirectory> {
        self.watched_directory.as_ref()
    }

    fn trusted_kinds(&mut self, oids: &[ObjectId]) -> SourceResult<Vec<Option<Kind>>> {
        let visible = self.visible(oids)?;
        // Only commits lie on a line.
        let line = self.line.as_ref().map(|line| Arc::clone(&line.history));
        let is_on_line = |oid: &ObjectId| {
            let place = line.as_ref().and_then(|line| line.place(oid));
            place.is_some()
        };
        let proven = oids.iter().zip(&visible);
        let proven = proven.filter(|(oid, visible)| **visible && !is_on_line(oid));
        let proven = proven.map(|(oid, _)| *oid).collect::<Vec<_>>();
        let handle = &self.reads.handle;
        let found = handle.block_on(self.operation.pinned_object_kinds(&proven))?;
        let mut kinds = Vec::with_capacity(proven.len());
        for (oid, found) in proven.into_iter().zip(found) {
            // Indexed kinds are optional. Only a proven visible body's verified
            // read may establish its kind without expanding the allowed closure.
            kinds.push(match found {
                Some(kind) => kind,
                None => handle.block_on(self.operation.read_object(oid))?.kind,
            });
        }
        let mut kinds = kinds.into_iter();
        let answers = visible.into_iter().zip(oids);
        let answers = answers.map(|(visible, oid)| match visible {
            false => None,
            true if is_on_line(oid) => Some(Kind::Commit),
            true => kinds.next(),
        });
        Ok(answers.collect())
    }

    fn may_hold(&mut self, oids: &[ObjectId]) -> SourceResult<Vec<bool>> {
        let mut may_hold = Vec::with_capacity(oids.len());
        for oids in raw(oids)?.chunks(QUESTION) {
            may_hold.extend(self.reads.wait(self.proof.may_hold(oids))?);
        }
        Ok(may_hold)
    }

    fn holds(&mut self, oids: &[ObjectId]) -> SourceResult<Vec<bool>> {
        Ok(self.visible(oids)?)
    }

    fn read(&mut self, oid: &ObjectId) -> SourceResult<Option<BaseObject>> {
        // A locator hit alone cannot authorize a dangling object.
        if self.visible(&[*oid])?.contains(&false) {
            return Ok(None);
        }
        self.read_proven(oid)
    }

    fn read_proven(&mut self, oid: &ObjectId) -> SourceResult<Option<BaseObject>> {
        Ok(Some(base_object(&self.object(oid)?)))
    }

    fn read_proven_together(&mut self, oids: &[ObjectId]) -> SourceResult<Vec<Option<BaseObject>>> {
        let mut count = oids.len().min(READ_TOGETHER);
        loop {
            let read = self.operation.read_objects(&oids[..count]);
            match self.reads.handle.block_on(read) {
                // Other requests can leave too little memory for all of them.
                Err(error) if count > 1 && error.is_short_of_memory() => count /= 2,
                // Each object leaves its place in the shared memory once it is copied.
                objects => {
                    let objects = objects?.into_iter();
                    return Ok(objects.map(|object| Some(base_object(&object))).collect());
                }
            }
        }
    }

    fn reaches(&mut self, from: &ObjectId, to: &ObjectId) -> SourceResult<Option<bool>> {
        // What no ref reaches, no committed object reaches either.
        match self.visible(&[*from, *to])?[..] {
            [true, true] => {}
            [true, false] => return Ok(Some(false)),
            _ => return Ok(None),
        }
        // A closure holds all that its tip reaches. So one that holds `from`
        // without `to` rules `to` out, and so does one that starts at `to`.
        let (first, others): (Vec<_>, Vec<_>) = self.base.iter().partition(|(name, tip)| {
            *tip == from || *tip == to || self.likely.contains(&name.as_str())
        });
        for (count, (name, tip)) in first.into_iter().chain(others).enumerate() {
            if count == PAGED_CLOSURES {
                self.load_checkpoint()?;
            }
            let found = self.in_ref(name, &[*from, *to])?;
            if found[0] && (!found[1] || tip == from || tip == to) {
                return Ok(Some(found[1] && tip == from));
            }
        }
        Ok(None)
    }
}

/// Validate an incoming graph against a repository opened from one capsule view.
///
/// The caller retains that exact authenticated view and passes it to
/// [`Prepared::upload_capsule`]. Its origin layout is distinct from the captured
/// view's private Git reader. Await cancellation and reader cleanup before
/// releasing scratch space, ref leases or GC fences.
pub async fn prepare_capsule(
    repository: RemoteGitRepository,
    visibility: impl Into<VisibilityReconciliation>,
    space: ScratchSpace,
    input: Option<impl BufRead + Send + 'static>,
    updates: Vec<RefUpdate>,
    visibility_bases: BTreeMap<String, (String, ObjectId)>,
    cancel: &CancellationToken,
    options: Options<impl Fn(&str) -> RefPolicy + Send + 'static>,
) -> Result<Prepared> {
    prepare_capsule_with_commit_observer(
        repository,
        visibility,
        space,
        input,
        updates,
        visibility_bases,
        cancel,
        options,
        None,
    )
    .await
}

/// Validate an incoming graph and optionally observe new commits on one ref.
#[expect(
    clippy::too_many_arguments,
    reason = "Keep the preparation inputs explicit while letting callers select commit observation"
)]
pub async fn prepare_capsule_with_commit_observer(
    repository: RemoteGitRepository,
    visibility: impl Into<VisibilityReconciliation>,
    space: ScratchSpace,
    input: Option<impl BufRead + Send + 'static>,
    mut updates: Vec<RefUpdate>,
    visibility_bases: BTreeMap<String, (String, ObjectId)>,
    cancel: &CancellationToken,
    options: Options<impl Fn(&str) -> RefPolicy + Send + 'static>,
    mut commit_observer: Option<(String, Box<receive_plan::CommitObserver<'static>>)>,
) -> Result<Prepared> {
    let prepared_repository = repository.clone();
    let inspect_visible_tip = options.inspect_visible_tip;
    let bases = visibility_bases.values().map(|(name, _)| name);
    let names = updates.iter().map(|update| &update.name).chain(bases);
    let store = options.layout.store().clone();
    with_source(
        &repository,
        &store,
        visibility.into(),
        names.cloned().collect(),
        inspect_visible_tip,
        cancel,
        move |source, base, flag, cancel| {
            source.subtree = options.subtree;
            source.watched_directory = options.watched_directory;
            source.line = options.history.map(|history| Line::new(history, false));
            let incoming = match input {
                None => IncomingPack::empty(&space),
                Some(mut input) => {
                    if input.fill_buf()?.is_empty()
                        && updates.iter().all(|update| update.new.is_none())
                    {
                        IncomingPack::empty(&space)
                    } else {
                        incoming_pack::quarantine(
                            input,
                            &space,
                            options.pack,
                            || cancel.is_cancelled(),
                            |oid, outside| source.stored_base(oid, outside),
                        )?
                    }
                }
            };
            // A client that knows no current ref sends what the repository has already. Refs
            // at such commits need none of it, and nothing should store it once more.
            let tips = updates.iter().filter_map(|update| update.new);
            let incoming = match source.visible(&tips.collect::<Vec<_>>())?.contains(&false) {
                true => incoming,
                false => IncomingPack::empty(&space),
            };
            let (plan, visibility, lenders, history) = plan_refs(
                &incoming,
                base,
                &mut updates,
                &visibility_bases,
                source,
                &options.policy,
                options.graph,
                &options.retained_tips,
                &mut commit_observer,
                options.borrow_closures,
                cancel,
            )?;
            for dependency in plan.pointers() {
                if source
                    .literals
                    .get(&dependency.blob.to_string())
                    .is_some_and(|size| *size != dependency.git_size)
                {
                    return Err(Error::Request(
                        "literal Git length differs from verified plan bytes",
                    ));
                }
            }
            // Every other ref was checked when it was pushed.
            let roots = updates
                .iter()
                .filter_map(|update| update.new)
                .collect::<Vec<_>>();
            let mut candidates = plan
                .pointers()
                .iter()
                .filter(|dependency| matches!(dependency.pointer, crab_git::PointerKind::Crab(_)))
                .map(|dependency| dependency.blob)
                .collect::<std::collections::BTreeSet<_>>();
            for oid in source.literals.keys() {
                candidates.insert(ObjectId::from_hex(oid.as_bytes()).map_err(|_| {
                    Error::Request("literal catalog contains an invalid blob identity")
                })?);
            }
            // The walk below asks for one object at a time. Answer these together.
            source.visible(&candidates.iter().copied().collect::<Vec<_>>())?;
            let mut visible_candidates = std::collections::BTreeSet::new();
            let managed_blobs = {
                let source = std::cell::RefCell::new(&mut *source);
                crab_git::pointer_intent::managed_blobs(
                    &roots,
                    &candidates,
                    options.graph,
                    &mut |oid| {
                        if let Some(object) = incoming.read_object(oid)? {
                            return Ok(Some(object));
                        }
                        source.borrow_mut().read(oid)
                    },
                    &mut |oid, kind| {
                        let visible = source.borrow_mut().visible(&[*oid])? == [true];
                        if visible && kind == Kind::Blob {
                            visible_candidates.insert(*oid);
                        }
                        Ok(visible)
                    },
                    || cancel.is_cancelled(),
                )
                .map_err(receive_plan::ReceivePlanError::from)?
            };
            if managed_blobs
                .iter()
                .any(|oid| source.literals.contains_key(&oid.to_string()))
            {
                return Err(Error::Request(
                    "literal Git blob cannot be reused as managed native content",
                ));
            }
            let pack = incoming.prepare(space.path(), options.pack.max_pack_bytes, flag)?;
            Ok(Prepared {
                repository: prepared_repository,
                layout: options.layout,
                plan,
                visibility,
                lenders,
                history,
                pack,
                content: None,
                captured_literals: source.literals.clone(),
                literal_intent: PointerCatalog::new(),
                managed_blobs,
                visible_candidates,
                updates,
            })
        },
    )
    .await
}

/// Validate objects verified while a fetched pack streamed, and plan visibility.
///
/// Applies the graph, policy, and exact visibility rules of [`prepare_capsule`]
/// without a quarantine or a prepared pack; the caller publishes the fetched
/// pack itself. Run it against the view the publication will commit to. The last
/// value is what [`Prepared::take_history`] would return.
pub async fn plan_verified(
    repository: RemoteGitRepository,
    visibility: impl Into<VisibilityReconciliation>,
    received: receive_plan::VerifiedObjects,
    mut updates: Vec<RefUpdate>,
    cancel: &CancellationToken,
    options: Options<impl Fn(&str) -> RefPolicy + Send + 'static>,
) -> Result<(
    ValidatedRefUpdates,
    BTreeMap<String, GitVisibilityEdit>,
    Option<Arc<BranchHistory>>,
)> {
    let store = options.layout.store().clone();
    with_source(
        &repository,
        &store,
        visibility.into(),
        updates.iter().map(|update| update.name.clone()).collect(),
        options.inspect_visible_tip,
        cancel,
        move |source, base, _, cancel| {
            source.subtree = options.subtree;
            source.watched_directory = options.watched_directory;
            source.line = options.history.map(|history| Line::new(history, false));
            let (plan, visibility, _, history) = plan_refs(
                &received,
                base,
                &mut updates,
                &BTreeMap::new(),
                source,
                &options.policy,
                options.graph,
                &options.retained_tips,
                &mut None,
                false,
                cancel,
            )?;
            Ok((plan, visibility, history))
        },
    )
    .await
}

/// Run `work` on a blocking worker with a proof-bound source for `repository`.
///
/// `likely` names the refs that `work` builds on. The reader operation closes
/// before this returns, after `work` and on every error, so callers may release
/// scratch space, leases, and fences afterwards.
async fn with_source<T: Send + 'static>(
    repository: &RemoteGitRepository,
    store: &crab_storage::Store,
    visibility: VisibilityReconciliation,
    mut likely: Vec<String>,
    inspect_visible_tip: Option<ObjectId>,
    cancel: &CancellationToken,
    work: impl FnOnce(
        &mut Source<'_>,
        &BTreeMap<String, ObjectId>,
        &Arc<AtomicBool>,
        &CancellationToken,
    ) -> Result<T>
    + Send
    + 'static,
) -> Result<T> {
    let base: BTreeMap<_, _> = repository
        .refs()
        .entries
        .iter()
        .map(|reference| (reference.name.clone(), reference.target))
        .collect();
    let head = repository.refs().head.as_ref();
    let head = head.map(|head| head.name.clone());
    // A new ref usually starts from the default branch.
    likely.extend(head.clone());
    // Closures of other refs would authorize objects that this repository hides.
    if !base.is_empty() && !visibility.covers(&base) {
        return Err(Error::Request(
            "Visibility proof differs from the repository refs",
        ));
    }
    let proof = match visibility {
        _ if base.is_empty() => Arc::new(CapturedVisibility::empty(store.clone())?),
        VisibilityReconciliation::Paged(proof) => proof,
        VisibilityReconciliation::Complete(index) => {
            let tips = base
                .iter()
                .map(|(name, tip)| (name.clone(), tip.to_string()))
                .collect();
            Arc::new(CapturedVisibility::new(store.clone(), index, &tips)?)
        }
    };
    let mut operation = repository
        .operation(OperationKind::Repository, cancel)
        .await?;
    let literals = match operation.literal_blobs().await {
        Ok(literals) => literals,
        Err(error) => return operation.finish(Err(error)).await.map_err(Error::from),
    };
    let handle = tokio::runtime::Handle::current();
    let repository = repository.clone();
    let cancel = cancel.clone();
    let flag = Arc::new(AtomicBool::new(false));
    let watched = cancel.clone();
    let watched_flag = Arc::clone(&flag);
    let watcher = tokio::spawn(async move {
        watched.cancelled().await;
        watched_flag.store(true, Ordering::Release);
    });
    // Blocking workers do not inherit the receive span; enter it here so
    // concurrent pack phases retain the originating operation identity.
    let span = tracing::Span::current();
    let work = tokio::task::spawn_blocking(move || {
        let _entered = span.enter();
        // Name another ref than the default branch where both share a tip. That
        // branch moves most often, so evidence should rarely build on it.
        let mut tips = base
            .iter()
            .filter(|(name, _)| Some(*name) != head.as_ref())
            .map(|(name, tip)| (*tip, name.as_str()))
            .collect::<HashMap<_, _>>();
        if let Some((name, tip)) = head.as_ref().and_then(|head| base.get_key_value(head)) {
            tips.entry(*tip).or_insert(name);
        }
        let mut source = Source {
            operation: &mut operation,
            walked: 0,
            literals,
            proof,
            pushed: BTreeMap::new(),
            listed: None,
            missed_recalls: 0,
            base: &base,
            tips,
            refs: repository.refs(),
            tagged: OnceCell::new(),
            likely: likely.iter().map(String::as_str).collect(),
            visible: HashMap::new(),
            priors: Vec::new(),
            line: None,
            inspect_visible_tip,
            subtree: None,
            watched_directory: None,
            reads: Reads {
                handle: handle.clone(),
                cancel: &cancel,
            },
        };
        let result = if cancel.is_cancelled() {
            Err(Error::Cancelled)
        } else {
            work(&mut source, &base, &flag, &cancel)
        };
        drop(source);
        let close = handle.block_on(operation.finish(Ok(())));
        match (result, close) {
            (result, Ok(())) => result,
            (Ok(_), Err(error)) => Err(error.into()),
            (Err(operation), Err(close)) => Err(Error::Close {
                operation: Box::new(operation),
                close,
            }),
        }
    })
    .await;
    watcher.abort();
    // Drain the cancellation observer after the blocking worker closes its reader.
    let _ = watcher.await;
    work?
}

/// The validated updates, the evidence for every new tip, the ref that each borrowed
/// closure comes from, and the history of a branch that these updates brought.
type RefPlan = (
    ValidatedRefUpdates,
    BTreeMap<String, GitVisibilityEdit>,
    BTreeMap<String, String>,
    Option<Arc<BranchHistory>>,
);

/// Validate one ref batch and plan exact visibility evidence for every new tip.
#[expect(
    clippy::too_many_arguments,
    reason = "receive and fetched-pack planning share every validation input"
)]
fn plan_refs<R: receive_plan::Received>(
    incoming: &R,
    base: &BTreeMap<String, ObjectId>,
    updates: &mut Vec<RefUpdate>,
    visibility_bases: &BTreeMap<String, (String, ObjectId)>,
    source: &mut Source<'_>,
    policy: &impl Fn(&str) -> RefPolicy,
    limits: GraphLimits,
    retained_tips: &BTreeMap<String, String>,
    commit_observer: &mut Option<(String, Box<receive_plan::CommitObserver<'static>>)>,
    borrow_closures: bool,
    cancel: &CancellationToken,
) -> Result<RefPlan> {
    let started = Instant::now();
    let mut received = ReceivedGraph::new(incoming);
    let mut plan =
        receive_plan::validate(&mut received, base, updates, policy, source, limits, || {
            cancel.is_cancelled()
        })?;
    // Validate only what was asked for. A previous commit is already published,
    // and damage in it must not refuse the update that repairs or removes it.
    for (name, reference) in retained_tips {
        let reached =
            plan.refs().contains_key(reference) && !plan.rewritten_refs().contains(reference);
        let Some(tip) = source.refs.find(reference).filter(|_| !reached) else {
            continue;
        };
        plan.retain_tip(name, tip.target, tip.peeled)?;
        updates.push(RefUpdate {
            name: name.clone(),
            old: None,
            new: Some(tip.target),
        });
    }
    tracing::info!(
        phase = "graph",
        objects = incoming.objects().count(),
        refs = updates.len(),
        elapsed_ms = started.elapsed().as_secs_f64() * 1000.0,
        "Git receive phase completed"
    );
    let started = Instant::now();
    // Every object is at hand now. A later walk would have to read them from storage.
    let history = BranchHistory::plan(&mut received, updates, source, limits)?;
    let history = match history {
        None => None,
        Some((history, closure)) => {
            source.fill(Arc::clone(&history), &closure)?;
            tracing::info!(
                phase = "history",
                elapsed_ms = started.elapsed().as_secs_f64() * 1000.0,
                "Git receive phase completed"
            );
            Some(history)
        }
    };
    let started = Instant::now();
    let mut visibility = BTreeMap::new();
    let mut lenders = BTreeMap::new();
    let mut count = 0usize;
    let tips = source.in_order(&mut received, updates, borrow_closures, limits)?;
    for (position, tip) in tips.iter().enumerate() {
        let Tip { update, new, .. } = *tip;
        let observer = commit_observer
            .as_mut()
            .filter(|(reference, _)| reference == &update.name);
        if let Some((name, tip)) = visibility_bases.get(&update.name)
            && base.get(name) != Some(tip)
        {
            return Err(Error::Request(
                "Visibility base changed during receive admission; retry",
            ));
        }
        let own = update.old.and(source.known(&update.name));
        source.priors = match (observer.is_some(), visibility_bases.get(&update.name)) {
            // Commit observation compares with this exact ref. A graph
            // borrowed from another ref can include newly published commits.
            (true, _) => own.into_iter().collect(),
            (false, Some((name, _))) => source.known(name).into_iter().collect(),
            (false, None) => {
                let kept = own.filter(|_| !plan.rewritten_refs().contains(&update.name));
                source.nearest_tips(&mut received, &update.name, new, kept, limits)?
            }
        };
        // Later views reject evidence whose base closure lacks its own tip.
        for prior in &source.priors {
            if source.in_closure(*prior, &[prior.tip])?.contains(&false) {
                return Err(Error::Request(
                    "Visibility base is absent from its captured proof",
                ));
            }
        }
        let proof = receive_plan::plan_visibility_with_commits(
            &mut received,
            new,
            source,
            limits,
            || cancel.is_cancelled(),
            observer.map(|(_, observe)| observe.as_mut()),
        )?;
        let described = match proof {
            // A private root can outlive every public ref in this transaction.
            // Keep its own closure even when a sibling just published the same tip.
            RefVisibility::Additive { added } if retained_tips.contains_key(&update.name) => {
                tip.list(source.everything(&added, limits.max_graph_steps)?)
            }
            RefVisibility::Additive { added } => {
                source.describe(&mut received, tip, added, borrow_closures, limits)?
            }
            RefVisibility::Replacement { objects } => tip.list(objects),
        };
        let Described {
            edit,
            lender,
            closure,
        } = described;
        count = count.saturating_add(edit.added.len() + edit.removed.len());
        if count > limits.max_graph_steps {
            return Err(Error::Request(
                "Combined ref visibility exceeds the graph object limit",
            ));
        }
        lenders.extend(lender.map(|lender| (update.name.clone(), lender)));
        visibility.insert(update.name.clone(), edit);
        if position + 1 < tips.len() {
            source.remember(tip, &closure)?;
        }
    }
    tracing::info!(
        phase = "visibility",
        objects = count,
        refs = visibility.len(),
        elapsed_ms = started.elapsed().as_secs_f64() * 1000.0,
        "Git receive phase completed"
    );
    Ok((plan, visibility, lenders, history))
}
