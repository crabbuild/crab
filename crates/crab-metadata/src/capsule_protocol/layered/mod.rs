use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use bytes::Bytes;
use serde::{Deserialize, Serialize};

use crate::capsule_protocol::{CapsuleGitPack, CapsuleRun, CapsuleSectionKind, PointerCatalog};
use crate::error::{MetadataError, Result};
use crate::git_visibility::{
    GitVisibilityCheckpointTransition, GitVisibilityClosure, GitVisibilityIndex, GitVisibilityOid,
    GitVisibilityOrdinalTransition, MAX_CHECKPOINT_FOOTER_TRANSITIONS_PER_REF, encode_oid,
};
use crate::validation::{validate_content_hash, validate_sha1};

mod catalog;
use super::RefHeadCache;
use super::ref_head::cache::{MAX_CACHE_BYTES, RefHeadCachePointer};
use super::shared::Shared;
pub use catalog::CatalogInput;
pub use catalog::CheckpointCatalog;
use catalog::PreparedCatalog;
#[cfg(feature = "storage")]
pub use catalog::{fold_checkpoint_catalog, merge_checkpoint_catalogs};

mod visibility_pages;
#[cfg(feature = "storage")]
pub use visibility_pages::LayeredVisibilityReader;
#[cfg(feature = "storage")]
pub(crate) use visibility_pages::RecordedStep;

const CHECKPOINT_MAGIC: &[u8; 8] = b"CRBCKP01";
pub(super) const CHECKPOINT_VERSION: u32 = 1;
const LAYER_MAGIC: &[u8; 8] = b"CRBPKL01";
const LAYER_VERSION: u32 = 1;
const TRAILER_BYTES: usize = 8 + 32 + 8;
pub(super) const MAX_CHECKPOINT_FOOTER_BYTES: usize = 8 * 1024 * 1024;
const MAX_LAYER_FOOTER_BYTES: usize = 8 * 1024 * 1024;
const MAX_PHYSICAL_SOURCES: usize = 64;
const MAX_SOURCE_MEMBERS: usize = 512;
// Checkpoint visibility is the same shared encoding over every ref, so it
// shares the transaction proof's ceiling.
const MAX_LAYERED_VISIBILITY_BYTES: usize =
    crate::git_visibility::MAX_GIT_VISIBILITY_INDEX_BYTES as usize;
pub(super) const MAX_CHECKPOINT_BYTES: u64 =
    (MAX_LAYERED_VISIBILITY_BYTES + MAX_CACHE_BYTES + MAX_CHECKPOINT_FOOTER_BYTES + TRAILER_BYTES)
        as u64;

pub(super) fn checkpoint_maximum_bytes(format: u32) -> Option<u64> {
    (format == CHECKPOINT_VERSION).then_some(MAX_CHECKPOINT_BYTES)
}

const MAX_LAYERED_VISIBILITY_REFS: usize = 100_000;
const MAX_LAYERED_VISIBILITY_TRANSITIONS: usize = 1_000_000;
const VISIBILITY_OBJECT_SET_DIGEST_DOMAIN: &[u8] = b"crab layered visibility object set\0";

/// Compute the stable digest used by the cold-clone object-set proof.
#[must_use]
pub fn visibility_object_set_digest(objects: &[GitVisibilityOid]) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(VISIBILITY_OBJECT_SET_DIGEST_DOMAIN);
    hasher.update(&(objects.len() as u64).to_be_bytes());
    for object in objects {
        hasher.update(object);
    }
    hasher.finalize().to_hex().to_string()
}

/// Source-bound visibility proof for a layered checkpoint.
///
/// Dense ref closures remain compact bitmaps in memory. The canonical page
/// encoding binds each closure and incremental transition to the OID dictionary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayeredVisibilitySnapshot {
    catalog_digest: String,
    objects: Vec<GitVisibilityOid>,
    member_admission: Option<Vec<LayeredObjectMember>>,
    refs: BTreeMap<String, GitVisibilityClosure>,
    transitions: BTreeMap<String, Vec<GitVisibilityOrdinalTransition>>,
    incremental_history: BTreeMap<String, Vec<GitVisibilityOrdinalTransition>>,
}

/// Authenticated physical source/member admission for one visibility ordinal.
///
/// The pair is bound to the ordered source catalog digest carried by the
/// enclosing checkpoint. It lets readers select the exact immutable pack
/// before loading any unrelated pack index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LayeredObjectMember {
    source_index: u16,
    member_index: u16,
}

impl LayeredObjectMember {
    /// Bind one visibility ordinal to a physical source member.
    pub const fn new(source_index: u16, member_index: u16) -> Self {
        Self {
            source_index,
            member_index,
        }
    }

    fn validate_sources(self, sources: &[PackSourceDescriptor]) -> Result<()> {
        if sources
            .get(usize::from(self.source_index))
            .and_then(|source| source.members().get(usize::from(self.member_index)))
            .is_none()
        {
            return Err(corrupt(
                "layered visibility admission is outside its checkpoint source inventory",
            ));
        }
        Ok(())
    }

    /// Return the zero-based source ordinal.
    #[must_use]
    pub const fn source_index(self) -> u16 {
        self.source_index
    }

    /// Return the zero-based member ordinal within that source.
    #[must_use]
    pub const fn member_index(self) -> u16 {
        self.member_index
    }
}

impl LayeredVisibilitySnapshot {
    /// Capture a compact proof bound to the exact ordered pack-source catalog.
    pub fn from_index(index: &GitVisibilityIndex, catalog_digest: &str) -> Result<Self> {
        validate_content_hash(
            catalog_digest,
            "layered visibility catalog digest",
            "capsule-protocol layered checkpoint",
        )?;
        let parts = index.ordinal_parts()?;
        let snapshot = Self {
            catalog_digest: catalog_digest.to_owned(),
            objects: parts.objects,
            member_admission: None,
            refs: parts.refs,
            transitions: parts.transitions,
            incremental_history: parts.incremental_history,
        };
        snapshot.validate()?;
        Ok(snapshot)
    }

    /// Capture a compact proof plus an authenticated source/member join.
    pub fn from_index_with_member_admission(
        index: &GitVisibilityIndex,
        catalog_digest: &str,
        member_admission: Vec<LayeredObjectMember>,
    ) -> Result<Self> {
        validate_content_hash(
            catalog_digest,
            "layered visibility catalog digest",
            "capsule-protocol layered checkpoint",
        )?;
        let parts = index.ordinal_parts()?;
        if member_admission.len() != parts.objects.len() {
            return Err(contract_error(
                "layered visibility member admission count does not match its dictionary",
            ));
        }
        let member_admission = remap_member_admission(member_admission, &parts.remap)?;
        let snapshot = Self {
            catalog_digest: catalog_digest.to_owned(),
            objects: parts.objects,
            member_admission: Some(member_admission),
            refs: parts.refs,
            transitions: parts.transitions,
            incremental_history: parts.incremental_history,
        };
        snapshot.validate()?;
        Ok(snapshot)
    }

    /// Return the immutable source-catalog identity bound to this proof.
    #[must_use]
    pub fn catalog_digest(&self) -> &str {
        &self.catalog_digest
    }

    /// Return the compact visibility object dictionary.
    #[must_use]
    pub fn objects(&self) -> &[GitVisibilityOid] {
        &self.objects
    }

    /// Return the authenticated source/member join, when this checkpoint has one.
    #[must_use]
    pub fn member_admission(&self) -> Option<&[LayeredObjectMember]> {
        self.member_admission.as_deref()
    }

    /// List one ref closure in dictionary order, which is ascending.
    #[cfg(feature = "storage")]
    fn objects_in_ref(&self, name: &str) -> Option<Vec<GitVisibilityOid>> {
        self.refs.get(name).map(|closure| {
            closure
                .positions()
                .into_iter()
                .filter_map(|position| self.objects.get(position as usize).copied())
                .collect()
        })
    }

    fn retained_bytes(&self) -> usize {
        let mut bytes = std::mem::size_of::<Self>()
            .saturating_add(self.catalog_digest.capacity())
            .saturating_add(self.objects.capacity().saturating_mul(20))
            .saturating_add(self.member_admission.as_ref().map_or(0, |members| {
                members
                    .capacity()
                    .saturating_mul(std::mem::size_of::<LayeredObjectMember>())
            }));
        // Include map nodes and spare vector capacity, including repeated sets
        // whose shared wire pages can be much smaller than their resident values.
        if !self.refs.is_empty() {
            bytes = bytes.saturating_add(1024);
        }
        for (name, positions) in &self.refs {
            bytes = bytes
                .saturating_add(128)
                .saturating_add(name.capacity())
                .saturating_add(match positions {
                    GitVisibilityClosure::Sparse(values) => values.capacity().saturating_mul(4),
                    GitVisibilityClosure::Bitmap(values) => values
                        .capacity()
                        .saturating_add(std::mem::size_of::<Vec<u8>>())
                        .saturating_add(2 * std::mem::size_of::<usize>()),
                });
        }
        for map in [&self.transitions, &self.incremental_history] {
            if !map.is_empty() {
                bytes = bytes.saturating_add(1024);
            }
            for (name, transitions) in map {
                bytes = bytes
                    .saturating_add(128)
                    .saturating_add(name.capacity())
                    .saturating_add(
                        transitions
                            .capacity()
                            .saturating_mul(std::mem::size_of::<GitVisibilityOrdinalTransition>()),
                    );
                for transition in transitions {
                    bytes = bytes.saturating_add(transition.objects.capacity().saturating_mul(4));
                }
            }
        }
        bytes
    }

    /// Return the stable digest of the complete visibility object dictionary.
    ///
    /// The digest is stored in the checkpoint footer so a cold reader can
    /// compare the downloaded Git index without fetching this potentially
    /// large visibility section.
    #[must_use]
    pub fn object_set_digest(&self) -> String {
        visibility_object_set_digest(&self.objects)
    }

    fn recent_transitions(
        &self,
        maximum_bytes: usize,
    ) -> Result<BTreeMap<String, Vec<GitVisibilityCheckpointTransition>>> {
        self.validate()?;
        // Complete history stays in authenticated pages. Footer hints must fit
        // after mandatory source metadata, even for a single very large push.
        let mut result = BTreeMap::new();
        let mut used = 2_usize;
        for (name, history) in &self.incremental_history {
            let name_bytes = serde_json::to_vec(name)
                .map_err(|source| MetadataError::CapsuleVisibilityRecord { source })?;
            let overhead = name_bytes.len() + 3 + usize::from(!result.is_empty());
            let mut remaining = maximum_bytes.saturating_sub(used + overhead);
            let mut transitions = Vec::new();
            for transition in history
                .iter()
                .rev()
                .take(MAX_CHECKPOINT_FOOTER_TRANSITIONS_PER_REF)
            {
                // Each quoted hexadecimal OID needs at least 42 bytes. Check
                // before expanding ordinals so a hint cannot allocate past its budget.
                if transition.objects.len() > remaining / 42 {
                    break;
                }
                let transition = GitVisibilityCheckpointTransition {
                    from_oid: encode_oid(&self.objects[transition.from_ordinal as usize]),
                    to_oid: encode_oid(&self.objects[transition.to_ordinal as usize]),
                    objects: transition
                        .objects
                        .iter()
                        .map(|ordinal| encode_oid(&self.objects[*ordinal as usize]))
                        .collect(),
                };
                let encoded = serde_json::to_vec(&transition)
                    .map_err(|source| MetadataError::CapsuleVisibilityRecord { source })?;
                let bytes = encoded.len() + usize::from(!transitions.is_empty());
                if bytes > remaining {
                    break;
                }
                remaining -= bytes;
                transitions.push(transition);
            }
            if !transitions.is_empty() {
                used = maximum_bytes - remaining;
                transitions.reverse();
                result.insert(name.clone(), transitions);
            }
        }
        Ok(result)
    }

    /// Encode the proof as canonical authenticated pages.
    pub fn encode(&self) -> Result<Bytes> {
        visibility_pages::encode(self)
    }

    /// Decode and validate the complete canonical page representation.
    pub(crate) fn decode(bytes: &[u8]) -> Result<Self> {
        visibility_pages::decode(bytes)
    }

    /// Restore the materialized visibility index after checking its catalog binding.
    pub fn to_index(
        &self,
        generation: u64,
        pack_index_hash: &str,
        git_validation_digest: &str,
        expected_catalog_digest: &str,
    ) -> Result<GitVisibilityIndex> {
        if self.catalog_digest != expected_catalog_digest {
            return Err(corrupt(
                "layered visibility proof does not match its pack-source catalog",
            ));
        }
        GitVisibilityIndex::from_ordinal_parts(
            generation,
            pack_index_hash,
            git_validation_digest,
            self.objects.clone(),
            self.refs.clone(),
            self.transitions.clone(),
            self.incremental_history.clone(),
        )
    }

    /// Transfer the validated ordinal proof into an independently editable index.
    fn into_index(
        self,
        generation: u64,
        pack_index_hash: &str,
        git_validation_digest: &str,
        expected_catalog_digest: &str,
    ) -> Result<GitVisibilityIndex> {
        if self.catalog_digest != expected_catalog_digest {
            return Err(corrupt(
                "layered visibility proof does not match its pack-source catalog",
            ));
        }
        GitVisibilityIndex::from_ordinal_parts(
            generation,
            pack_index_hash,
            git_validation_digest,
            self.objects,
            self.refs,
            self.transitions,
            self.incremental_history,
        )
    }

    fn validate(&self) -> Result<()> {
        validate_content_hash(
            &self.catalog_digest,
            "layered visibility catalog digest",
            "capsule-protocol layered checkpoint",
        )?;
        if self.refs.len() > MAX_LAYERED_VISIBILITY_REFS
            || self.objects.len() as u64 > crate::git_visibility::MAX_GIT_VISIBILITY_OBJECTS
        {
            return Err(corrupt("layered visibility proof exceeds its count bound"));
        }
        let object_count = self.objects.len();
        if self.objects.windows(2).any(|window| window[0] >= window[1]) {
            return Err(corrupt(
                "layered visibility dictionary is not in canonical order",
            ));
        }
        if let Some(admission) = &self.member_admission {
            if admission.len() != object_count {
                return Err(corrupt(
                    "layered visibility member admission count does not match its dictionary",
                ));
            }
            if admission.iter().any(|member| {
                usize::from(member.source_index) >= MAX_PHYSICAL_SOURCES
                    || usize::from(member.member_index) >= MAX_SOURCE_MEMBERS
            }) {
                return Err(corrupt(
                    "layered visibility member admission is outside its bounds",
                ));
            }
        }
        for (name, closure) in &self.refs {
            validate_visibility_ref(name)?;
            closure.validate(object_count)?;
        }
        validate_transition_map(&self.transitions, &self.refs, object_count, 64)?;
        validate_transition_map(
            &self.incremental_history,
            &self.refs,
            object_count,
            MAX_LAYERED_VISIBILITY_TRANSITIONS,
        )?;
        Ok(())
    }
}

fn remap_member_admission(
    member_admission: Vec<LayeredObjectMember>,
    remap: &[u32],
) -> Result<Vec<LayeredObjectMember>> {
    if member_admission.len() != remap.len() {
        return Err(contract_error(
            "layered visibility member admission count does not match its dictionary",
        ));
    }
    let mut canonical = vec![None; remap.len()];
    for (original, member) in member_admission.into_iter().enumerate() {
        let canonical_position = usize::try_from(remap[original])
            .map_err(|_| contract_error("layered visibility ordinal remap overflows"))?;
        let slot = canonical
            .get_mut(canonical_position)
            .ok_or_else(|| contract_error("layered visibility ordinal remap is invalid"))?;
        if slot.replace(member).is_some() {
            return Err(contract_error(
                "layered visibility ordinal remap repeats a position",
            ));
        }
    }
    canonical
        .into_iter()
        .map(|member| {
            member.ok_or_else(|| contract_error("layered visibility ordinal remap is incomplete"))
        })
        .collect()
}

fn validate_positions(positions: &[u32], object_count: usize) -> Result<()> {
    validate_position_order(positions)?;
    if positions.iter().any(|position| {
        usize::try_from(*position)
            .ok()
            .is_none_or(|position| position >= object_count)
    }) {
        return Err(corrupt(
            "layered visibility position is outside its dictionary",
        ));
    }
    Ok(())
}

fn validate_position_order(positions: &[u32]) -> Result<()> {
    if positions.windows(2).any(|pair| pair[0] >= pair[1]) {
        return Err(corrupt(
            "layered visibility positions must be sorted and deduplicated",
        ));
    }
    Ok(())
}

fn validate_transition_map(
    transitions: &BTreeMap<String, Vec<GitVisibilityOrdinalTransition>>,
    refs: &BTreeMap<String, GitVisibilityClosure>,
    object_count: usize,
    maximum: usize,
) -> Result<()> {
    for (name, entries) in transitions {
        let reference = refs
            .get(name)
            .ok_or_else(|| corrupt("layered visibility transition ref is absent"))?;
        if entries.len() > maximum {
            return Err(corrupt(
                "layered visibility transition count exceeds its bound",
            ));
        }
        for entry in entries {
            if usize::try_from(entry.from_ordinal)
                .ok()
                .is_none_or(|value| value >= object_count)
                || usize::try_from(entry.to_ordinal)
                    .ok()
                    .is_none_or(|value| value >= object_count)
                || !reference.contains(entry.from_ordinal)
                || !reference.contains(entry.to_ordinal)
            {
                return Err(corrupt(
                    "layered visibility transition endpoints are invalid",
                ));
            }
            validate_positions(&entry.objects, object_count)?;
            if entry
                .objects
                .iter()
                .any(|position| !reference.contains(*position))
            {
                return Err(corrupt(
                    "layered visibility transition escapes its ref closure",
                ));
            }
        }
    }
    Ok(())
}

fn validate_visibility_ref(name: &str) -> Result<()> {
    if name.is_empty() || name.bytes().any(|byte| byte.is_ascii_control()) {
        return Err(corrupt("layered visibility proof contains an invalid ref"));
    }
    Ok(())
}

/// The immutable object containing one bounded pack inventory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PackSourceKind {
    /// A capsule run whose members retain their original capsule bytes.
    CapsuleRun,
    /// A standalone geometric roll-up layer.
    PackLayer,
}

/// One authenticated byte range inside a pack source object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackRange {
    offset: u64,
    length: u64,
    blake3: String,
}

impl PackRange {
    /// Create one non-empty range with its content commitment.
    pub fn new(offset: u64, bytes: &[u8]) -> Result<Self> {
        let length = u64::try_from(bytes.len())
            .map_err(|_| contract_error("pack range length cannot be represented"))?;
        if length == 0 {
            return Err(contract_error("pack ranges must be non-empty"));
        }
        Ok(Self {
            offset,
            length,
            blake3: blake3::hash(bytes).to_hex().to_string(),
        })
    }

    pub(crate) fn from_parts(offset: u64, length: u64, blake3: impl Into<String>) -> Result<Self> {
        if length == 0 {
            return Err(contract_error("pack ranges must be non-empty"));
        }
        let range = Self {
            offset,
            length,
            blake3: blake3.into(),
        };
        validate_content_hash(
            &range.blake3,
            "pack range hash",
            "capsule-protocol layered pack",
        )?;
        Ok(range)
    }

    /// Return the absolute source-object offset.
    #[must_use]
    pub const fn offset(&self) -> u64 {
        self.offset
    }

    /// Return the range length.
    #[must_use]
    pub const fn length(&self) -> u64 {
        self.length
    }

    /// Return the BLAKE3 commitment of the range.
    #[must_use]
    pub fn blake3(&self) -> &str {
        &self.blake3
    }

    fn end(&self) -> Result<u64> {
        self.offset
            .checked_add(self.length)
            .ok_or_else(|| corrupt("pack range overflowed"))
    }
}

/// Immutable Git pack and sidecar evidence inside one physical source.
///
/// Copies share one record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PackMemberDescriptor(Shared<PackMemberRecord>);

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(Clone))]
#[serde(deny_unknown_fields)]
struct PackMemberRecord {
    pack: PackRange,
    index: PackRange,
    reverse_index: PackRange,
    locator: PackRange,
    git_checksum: String,
    object_count: u64,
    external_delta_bases: Vec<String>,
}

impl PackMemberDescriptor {
    /// Bind one complete Git pack and its authenticated sidecars.
    pub fn new(
        pack: PackRange,
        index: PackRange,
        reverse_index: PackRange,
        locator: PackRange,
        git_checksum: impl Into<String>,
        object_count: u64,
        external_delta_bases: Vec<String>,
    ) -> Result<Self> {
        let descriptor = Self(Shared::new(PackMemberRecord {
            pack,
            index,
            reverse_index,
            locator,
            git_checksum: git_checksum.into(),
            object_count,
            external_delta_bases,
        }));
        descriptor.validate(u64::MAX, 0)?;
        Ok(descriptor)
    }

    /// Construct a member whose sections are laid out in a standalone layer.
    pub fn from_pack(pack: &CapsuleGitPack) -> Result<(Self, Vec<u8>)> {
        let mut body = Vec::new();
        let pack_range = append_range(&mut body, pack.pack_bytes())?;
        let index_range = append_range(&mut body, pack.index_bytes())?;
        let reverse_range = append_range(&mut body, pack.reverse_index_bytes())?;
        let locator_range = append_range(&mut body, pack.locator_bytes())?;
        let descriptor = Self::new(
            pack_range,
            index_range,
            reverse_range,
            locator_range,
            pack.git_checksum(),
            pack.object_count(),
            pack.external_delta_bases().to_vec(),
        )?;
        Ok((descriptor, body))
    }

    /// Return the pack body range.
    #[must_use]
    pub fn pack(&self) -> &PackRange {
        &self.0.pack
    }

    /// Return the index range.
    #[must_use]
    pub fn index(&self) -> &PackRange {
        &self.0.index
    }

    /// Return the reverse-index range.
    #[must_use]
    pub fn reverse_index(&self) -> &PackRange {
        &self.0.reverse_index
    }

    /// Return the object-locator range.
    #[must_use]
    pub fn locator(&self) -> &PackRange {
        &self.0.locator
    }

    /// Return the Git pack checksum.
    #[must_use]
    pub fn git_checksum(&self) -> &str {
        &self.0.git_checksum
    }

    /// Return the number of objects proven by the index.
    #[must_use]
    pub fn object_count(&self) -> u64 {
        self.0.object_count
    }

    /// Return external `REF_DELTA` bases required by this member.
    #[must_use]
    pub fn external_delta_bases(&self) -> &[String] {
        &self.0.external_delta_bases
    }

    /// Compare all content commitments and Git evidence independently of physical offsets.
    #[must_use]
    pub fn has_same_content(&self, other: &Self) -> bool {
        self.0.git_checksum == other.0.git_checksum
            && self.0.object_count == other.0.object_count
            && self.0.external_delta_bases == other.0.external_delta_bases
            && [
                &self.0.pack,
                &self.0.index,
                &self.0.reverse_index,
                &self.0.locator,
            ]
            .into_iter()
            .zip([
                &other.0.pack,
                &other.0.index,
                &other.0.reverse_index,
                &other.0.locator,
            ])
            .all(|(left, right)| left.length == right.length && left.blake3 == right.blake3)
    }

    fn validate(&self, source_size: u64, control_offset: u64) -> Result<()> {
        validate_sha1(
            &self.0.git_checksum,
            "pack member Git checksum",
            "capsule-protocol layered pack",
        )?;
        let dependency_count = u64::try_from(self.0.external_delta_bases.len())
            .map_err(|_| corrupt("pack member dependency count cannot be represented"))?;
        if self.0.object_count == 0 || dependency_count > self.0.object_count {
            return Err(corrupt("pack member object or dependency count is invalid"));
        }
        let ranges = [
            &self.0.pack,
            &self.0.index,
            &self.0.reverse_index,
            &self.0.locator,
        ];
        let mut previous_end = 0_u64;
        for range in ranges {
            validate_content_hash(
                range.blake3(),
                "pack member range hash",
                "capsule-protocol layered pack",
            )?;
            let end = range.end()?;
            if range.offset() < control_offset || range.offset() < previous_end || end > source_size
            {
                return Err(corrupt("pack member range is outside its source"));
            }
            previous_end = end;
        }
        for base in &self.0.external_delta_bases {
            validate_sha1(
                base,
                "pack member external delta base",
                "capsule-protocol layered pack",
            )?;
        }
        Ok(())
    }
}

/// One physical immutable source in a layered checkpoint. Copies share one record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PackSourceDescriptor(Shared<PackSourceRecord>);

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(Clone))]
#[serde(deny_unknown_fields)]
struct PackSourceRecord {
    kind: PackSourceKind,
    object_hash: String,
    object_size: u64,
    control_offset: u64,
    control_size: u64,
    control_hash: String,
    members: Vec<PackMemberDescriptor>,
}

impl PackSourceDescriptor {
    /// Bind one immutable source and its member directory.
    pub fn new(
        kind: PackSourceKind,
        object_hash: impl Into<String>,
        object_size: u64,
        control_offset: u64,
        control_size: u64,
        control_hash: impl Into<String>,
        members: Vec<PackMemberDescriptor>,
    ) -> Result<Self> {
        let descriptor = Self(Shared::new(PackSourceRecord {
            kind,
            object_hash: object_hash.into(),
            object_size,
            control_offset,
            control_size,
            control_hash: control_hash.into(),
            members,
        }));
        descriptor.validate()?;
        Ok(descriptor)
    }

    /// Build a source descriptor over the pack members nested in one capsule run.
    pub fn from_capsule_run(run: &CapsuleRun) -> Result<Self> {
        PackSourceDescriptor::new(
            PackSourceKind::CapsuleRun,
            run.hash(),
            run.bytes().len() as u64,
            run.control_offset(),
            run.control_size(),
            run.footer_hash(),
            run.git_packs().to_vec(),
        )
    }

    /// Return the source kind.
    #[must_use]
    pub fn kind(&self) -> PackSourceKind {
        self.0.kind
    }

    /// Return the immutable source object hash.
    #[must_use]
    pub fn object_hash(&self) -> &str {
        &self.0.object_hash
    }

    /// Return the immutable source object size.
    #[must_use]
    pub fn object_size(&self) -> u64 {
        self.0.object_size
    }

    /// Return the source control offset.
    #[must_use]
    pub fn control_offset(&self) -> u64 {
        self.0.control_offset
    }

    /// Return the source control size.
    #[must_use]
    pub fn control_size(&self) -> u64 {
        self.0.control_size
    }

    /// Return the control suffix commitment.
    #[must_use]
    pub fn control_hash(&self) -> &str {
        &self.0.control_hash
    }

    /// Return every authenticated pack member in source order.
    #[must_use]
    pub fn members(&self) -> &[PackMemberDescriptor] {
        &self.0.members
    }

    /// Return the aggregate compressed member bytes.
    pub fn compressed_bytes(&self) -> Result<u64> {
        self.0.members.iter().try_fold(0_u64, |total, member| {
            total
                .checked_add(member.pack().length())
                .ok_or_else(|| corrupt("pack source byte count overflowed"))
        })
    }

    /// Return the aggregate object count.
    pub fn object_count(&self) -> Result<u64> {
        self.0.members.iter().try_fold(0_u64, |total, member| {
            total
                .checked_add(member.object_count())
                .ok_or_else(|| corrupt("pack source object count overflowed"))
        })
    }

    fn validate(&self) -> Result<()> {
        validate_content_hash(
            &self.0.object_hash,
            "pack source object hash",
            "capsule-protocol layered pack",
        )?;
        validate_content_hash(
            &self.0.control_hash,
            "pack source control hash",
            "capsule-protocol layered pack",
        )?;
        if self.0.object_size == 0
            || self.0.control_size == 0
            || self.0.members.is_empty()
            || self.0.members.len() > MAX_SOURCE_MEMBERS
            || self.0.control_offset >= self.0.object_size
            || self.0.control_offset.checked_add(self.0.control_size) != Some(self.0.object_size)
        {
            return Err(corrupt("pack source bounds or member count are invalid"));
        }
        let mut previous_member_end = 0_u64;
        let mut members_by_hash = BTreeMap::<&str, &PackMemberDescriptor>::new();
        for member in &self.0.members {
            member.validate(self.0.object_size, 0)?;
            let ranges = [
                member.pack(),
                member.index(),
                member.reverse_index(),
                member.locator(),
            ];
            if member.pack().offset() < previous_member_end {
                return Err(corrupt("pack source members overlap or are out of order"));
            }
            if ranges
                .iter()
                .any(|range| range.end().is_ok_and(|end| end > self.0.control_offset))
            {
                return Err(corrupt("pack member overlaps its control suffix"));
            }
            // Runs retain capsule copies and their member ordinals. Repeated
            // content is valid, but conflicting evidence must never be deduplicated.
            if let Some(previous) = members_by_hash.insert(member.pack().blake3(), member)
                && !previous.has_same_content(member)
            {
                return Err(corrupt(
                    "pack source has conflicting evidence for one pack identity",
                ));
            }
            previous_member_end = member
                .locator()
                .end()
                .map_err(|_| corrupt("pack source member range overflowed"))?;
        }
        Ok(())
    }
}

/// Compute the immutable catalog identity for an ordered layered source set.
///
/// The digest covers every source/member identity and range commitment. It is
/// intentionally independent of checkpoint generation so unchanged members
/// retain the same ordinal namespace across later checkpoints.
pub fn source_catalog_digest(sources: &[PackSourceDescriptor]) -> Result<String> {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"crab.v2.layered-source-catalog.v1\0");
    for source in sources {
        hasher.update(match source.kind() {
            PackSourceKind::CapsuleRun => b"run\0" as &[u8],
            PackSourceKind::PackLayer => b"layer\0",
        });
        hash_text(&mut hasher, source.object_hash());
        hasher.update(&source.object_size().to_be_bytes());
        hasher.update(&source.control_offset().to_be_bytes());
        hasher.update(&source.control_size().to_be_bytes());
        hash_text(&mut hasher, source.control_hash());
        for member in source.members() {
            hash_range(&mut hasher, member.pack());
            hash_range(&mut hasher, member.index());
            hash_range(&mut hasher, member.reverse_index());
            hash_range(&mut hasher, member.locator());
            hash_text(&mut hasher, member.git_checksum());
            hasher.update(&member.object_count().to_be_bytes());
            for base in member.external_delta_bases() {
                hash_text(&mut hasher, base);
            }
            hasher.update(&[0xff]);
        }
        hasher.update(&[0xfe]);
    }
    Ok(hasher.finalize().to_hex().to_string())
}

fn hash_text(hasher: &mut blake3::Hasher, value: &str) {
    hasher.update(&(value.len() as u64).to_be_bytes());
    hasher.update(value.as_bytes());
}

fn hash_range(hasher: &mut blake3::Hasher, range: &PackRange) {
    hasher.update(&range.offset.to_be_bytes());
    hasher.update(&range.length.to_be_bytes());
    hash_text(hasher, &range.blake3);
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LayerFooter {
    version: u32,
    control_offset: u64,
    member: PackMemberDescriptor,
}

/// One standalone immutable geometric pack layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackLayer {
    bytes: Bytes,
    hash: String,
    footer_hash: String,
    footer: LayerFooter,
}

impl PackLayer {
    /// Build and authenticate one standalone layer from a complete Git pack.
    pub fn build(pack: &CapsuleGitPack) -> Result<Self> {
        let (member, mut body) = PackMemberDescriptor::from_pack(pack)?;
        let control_offset = u64::try_from(body.len())
            .map_err(|_| contract_error("pack layer control offset cannot be represented"))?;
        let footer = LayerFooter {
            version: LAYER_VERSION,
            control_offset,
            member,
        };
        let footer_bytes = serde_json::to_vec(&footer).map_err(|source| {
            MetadataError::Internal(format!("pack layer footer serialization failed: {source}"))
        })?;
        if footer_bytes.len() > MAX_LAYER_FOOTER_BYTES {
            return Err(contract_error("pack layer footer exceeds its size bound"));
        }
        body.extend_from_slice(&footer_bytes);
        body.extend_from_slice(&(footer_bytes.len() as u64).to_be_bytes());
        body.extend_from_slice(blake3::hash(&footer_bytes).as_bytes());
        body.extend_from_slice(LAYER_MAGIC);
        Self::decode(Bytes::from(body))
    }

    /// Decode and authenticate one complete layer object.
    pub fn decode(bytes: Bytes) -> Result<Self> {
        let (footer, footer_start, footer_hash) = decode_layer_footer(&bytes)?;
        validate_layer_footer(&footer, footer_start as u64, bytes.len() as u64)?;
        let hash = blake3::hash(&bytes).to_hex().to_string();
        Ok(Self {
            bytes,
            hash,
            footer_hash,
            footer,
        })
    }

    /// Return the complete encoded layer object.
    #[must_use]
    pub fn bytes(&self) -> &Bytes {
        &self.bytes
    }

    /// Return the immutable layer object hash.
    #[must_use]
    pub fn hash(&self) -> &str {
        &self.hash
    }

    /// Return the authenticated footer hash.
    #[must_use]
    pub fn footer_hash(&self) -> &str {
        &self.footer_hash
    }

    /// Return the authenticated pack member descriptor.
    #[must_use]
    pub fn member(&self) -> &PackMemberDescriptor {
        &self.footer.member
    }

    /// Build the source descriptor used by a layered checkpoint.
    pub fn source_descriptor(&self) -> Result<PackSourceDescriptor> {
        PackSourceDescriptor::new(
            PackSourceKind::PackLayer,
            self.hash.clone(),
            self.bytes.len() as u64,
            self.footer.control_offset,
            self.bytes.len() as u64 - self.footer.control_offset,
            self.footer_hash.clone(),
            vec![self.footer.member.clone()],
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckpointFooter {
    version: u32,
    covered_generation: u64,
    covered_root_digest: String,
    control_offset: u64,
    sections: Vec<LayerSectionLocation>,
    sources: Vec<PackSourceDescriptor>,
    #[serde(default)]
    cold_clone_object_set_digest: Option<String>,
    #[serde(default)]
    cold_clone_object_count: Option<u64>,
    #[serde(default)]
    visibility_transitions: BTreeMap<String, Vec<GitVisibilityCheckpointTransition>>,
    visibility_pages: Option<visibility_pages::Descriptor>,
    catalog: Option<CheckpointCatalog>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "RefHeadCachePointer::deserialize_optional"
    )]
    ref_heads: Option<RefHeadCachePointer>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LayerSectionLocation {
    kind: CapsuleSectionKind,
    offset: u64,
    length: u64,
    blake3: String,
}

/// Metadata-only authenticated v2 checkpoint.
#[derive(Debug, Clone)]
pub struct LayeredCheckpoint {
    bytes: Bytes,
    owned_buffer_bytes: Option<usize>,
    hash: String,
    footer_hash: String,
    footer: CheckpointFooter,
    object_size: u64,
    control_offset: u64,
    control_only: bool,
    catalog_objects: BTreeMap<[u8; 32], Bytes>,
    visibility: Arc<OnceLock<LayeredVisibilitySnapshot>>,
}

impl PartialEq for LayeredCheckpoint {
    fn eq(&self, other: &Self) -> bool {
        // Decoded proofs and pending catalog objects are runtime state. The
        // footer commits to their identities independently of cache residency.
        self.bytes == other.bytes
            && self.hash == other.hash
            && self.footer_hash == other.footer_hash
            && self.footer == other.footer
            && self.object_size == other.object_size
            && self.control_offset == other.control_offset
            && self.control_only == other.control_only
    }
}

impl Eq for LayeredCheckpoint {}

impl LayeredCheckpoint {
    /// Retain authenticated ref-head receipts across physical-only checkpoint replacement.
    pub fn ref_head_cache(&self) -> Result<Option<RefHeadCache>> {
        let Some(pointer) = &self.footer.ref_heads else {
            return Ok(None);
        };
        if self.control_only {
            return Err(contract_error(
                "ref-head cache requires the complete checkpoint body",
            ));
        }
        pointer
            .verify(
                self.bytes
                    .slice(pointer.range.offset() as usize..self.control_offset as usize),
            )
            .map(Some)
    }

    /// Build a metadata-only checkpoint with the compact ordinal proof.
    pub fn build(
        covered_generation: u64,
        covered_root_digest: &str,
        sources: Vec<PackSourceDescriptor>,
        pointer_catalog: PointerCatalog,
        visibility: Option<LayeredVisibilitySnapshot>,
    ) -> Result<Self> {
        Self::build_with_catalog(
            covered_generation,
            covered_root_digest,
            sources,
            CatalogInput::New(pointer_catalog),
            visibility,
            true,
            None,
            MAX_CHECKPOINT_BYTES,
        )
    }

    /// Build a checkpoint around an already durable immutable catalog root.
    ///
    /// The caller verifies newly folded pages or retains a captured root, and
    /// holds their GC fence until the replacement checkpoint becomes visible.
    pub fn build_with_catalog_root(
        covered_generation: u64,
        covered_root_digest: &str,
        sources: Vec<PackSourceDescriptor>,
        catalog: Option<CheckpointCatalog>,
        visibility: Option<LayeredVisibilitySnapshot>,
    ) -> Result<Self> {
        Self::build_with_catalog(
            covered_generation,
            covered_root_digest,
            sources,
            CatalogInput::Durable(catalog.map(Box::new)),
            visibility,
            true,
            None,
            MAX_CHECKPOINT_BYTES,
        )
    }

    /// Build complete metadata, admitting captured ref heads only within the publication budget.
    ///
    /// With `has_hints`, the footer repeats the newest steps between ref tips. Clients
    /// that read the repository themselves then need no visibility pages for a small
    /// fetch. Everyone else downloads and parses the hints for nothing.
    pub fn build_with_catalog(
        covered_generation: u64,
        covered_root_digest: &str,
        sources: Vec<PackSourceDescriptor>,
        catalog: CatalogInput,
        visibility: Option<LayeredVisibilitySnapshot>,
        has_hints: bool,
        ref_heads: Option<&RefHeadCache>,
        maximum_bytes: u64,
    ) -> Result<Self> {
        if let Some(snapshot) = &visibility {
            for member in snapshot.member_admission().unwrap_or_default() {
                member.validate_sources(&sources)?;
            }
        }
        let cold_clone_object_set_digest = visibility
            .as_ref()
            .map(LayeredVisibilitySnapshot::object_set_digest);
        let cold_clone_object_count = visibility
            .as_ref()
            .map(|snapshot| {
                u64::try_from(snapshot.objects().len())
                    .map_err(|_| contract_error("layered visibility object count overflows"))
            })
            .transpose()?;
        let encoded_visibility = match &visibility {
            Some(value) => Some((
                CapsuleSectionKind::VisibilityOrdinalSnapshot,
                value.encode()?,
            )),
            None => None,
        };
        validate_content_hash(
            covered_root_digest,
            "layered checkpoint covered root digest",
            "capsule-protocol layered checkpoint",
        )?;
        if sources.is_empty() || sources.len() > MAX_PHYSICAL_SOURCES {
            return Err(contract_error(
                "layered checkpoint source count is out of bounds",
            ));
        }
        let mut body = Vec::new();
        let mut sections = Vec::new();
        let PreparedCatalog {
            source: catalog,
            objects: catalog_objects,
        } = catalog.prepare()?;
        if let Some((kind, visibility)) = encoded_visibility {
            append_section(&mut body, &mut sections, kind, visibility)?;
        }
        let visibility_pages = sections
            .iter()
            .find(|section| section.kind == CapsuleSectionKind::VisibilityOrdinalSnapshot)
            .map(|section| {
                visibility_pages::Descriptor::decode(
                    &body[section.offset as usize..(section.offset + section.length) as usize],
                )
            })
            .transpose()?;
        let control_offset = 0_u64;
        let mut footer = CheckpointFooter {
            version: CHECKPOINT_VERSION,
            covered_generation,
            covered_root_digest: covered_root_digest.to_owned(),
            control_offset,
            sections,
            sources,
            cold_clone_object_set_digest,
            cold_clone_object_count,
            visibility_transitions: BTreeMap::new(),
            visibility_pages,
            catalog,
            ref_heads: None,
        };
        validate_source_inventory(&footer.sources)?;
        for source in &footer.sources {
            source.validate()?;
        }
        let mut footer_bytes = serde_json::to_vec(&footer).map_err(|source| {
            MetadataError::Internal(format!(
                "layered checkpoint footer serialization failed: {source}"
            ))
        })?;
        if footer_bytes.len() > MAX_CHECKPOINT_FOOTER_BYTES {
            return Err(MetadataError::CheckpointFooterSize {
                bytes: footer_bytes.len(),
                maximum: MAX_CHECKPOINT_FOOTER_BYTES,
            });
        }
        if let Some(snapshot) = visibility.as_ref().filter(|_| has_hints) {
            footer.visibility_transitions = snapshot
                .recent_transitions(MAX_CHECKPOINT_FOOTER_BYTES - footer_bytes.len() + 2)?;
            footer_bytes = serde_json::to_vec(&footer)
                .map_err(|source| MetadataError::CapsuleVisibilityRecord { source })?;
        }
        // The cache is read-ahead, never authority. Do not turn a previously
        // admissible checkpoint into an output-limit failure to retain it.
        let mut cache_bytes = None;
        if let Some(cache) = ref_heads {
            let pointer = RefHeadCachePointer {
                origin: cache.origin.clone(),
                range: PackRange::new(body.len() as u64, &cache.bytes)?,
            };
            footer.ref_heads = Some(pointer);
            let candidate = serde_json::to_vec(&footer)
                .map_err(|source| MetadataError::RefHeadCacheRecord { source })?;
            let size = body.len() as u64
                + cache.bytes.len() as u64
                + candidate.len() as u64
                + TRAILER_BYTES as u64;
            let catalog_bytes = if catalog_objects.is_empty() {
                footer
                    .catalog
                    .as_ref()
                    .map_or(0, CheckpointCatalog::encoded_bytes)
            } else {
                catalog_objects.values().map(|body| body.len() as u64).sum()
            };
            if candidate.len() <= MAX_CHECKPOINT_FOOTER_BYTES
                && size <= MAX_CHECKPOINT_BYTES
                && size
                    .checked_add(catalog_bytes)
                    .is_some_and(|size| size <= maximum_bytes)
            {
                cache_bytes = Some(&cache.bytes);
                footer_bytes = candidate;
            } else {
                footer.ref_heads = None;
            }
        }
        // Appending the footer to a full visibility buffer must not double its
        // retained capacity and unnecessarily exclude it from the bounded pool.
        body.reserve_exact(
            cache_bytes.map_or(0, |bytes| bytes.len()) + footer_bytes.len() + TRAILER_BYTES,
        );
        if let Some(bytes) = cache_bytes {
            body.extend_from_slice(bytes);
        }
        body.extend_from_slice(&footer_bytes);
        body.extend_from_slice(&(footer_bytes.len() as u64).to_be_bytes());
        body.extend_from_slice(blake3::hash(&footer_bytes).as_bytes());
        body.extend_from_slice(CHECKPOINT_MAGIC);
        let owned_buffer_bytes = body.capacity();
        let mut checkpoint = Self::decode(Bytes::from(body))?;
        checkpoint.owned_buffer_bytes = Some(owned_buffer_bytes);
        checkpoint.catalog_objects = catalog_objects;
        if let Some(snapshot) = visibility {
            // Source bindings and canonical encoding were validated above.
            // Reuse that proof rather than decoding freshly encoded pages.
            checkpoint.visibility.get_or_init(|| snapshot);
        }
        Ok(checkpoint)
    }

    /// Decode and authenticate one layered checkpoint object.
    pub fn decode(bytes: Bytes) -> Result<Self> {
        if bytes.len() as u64 > MAX_CHECKPOINT_BYTES {
            return Err(corrupt("layered checkpoint exceeds its encoded size bound"));
        }
        let (footer, footer_start, footer_hash) = decode_checkpoint_footer(&bytes)?;
        validate_checkpoint_footer(&footer, footer_start as u64, bytes.len() as u64)?;
        if let Some(pointer) = &footer.ref_heads {
            pointer
                .verify(bytes.slice(pointer.range.offset() as usize..footer_start))?
                .validate()?;
        }
        let hash = blake3::hash(&bytes).to_hex().to_string();
        let object_size = u64::try_from(bytes.len())
            .map_err(|_| corrupt("layered checkpoint size cannot be represented"))?;
        let control_offset = u64::try_from(footer_start)
            .map_err(|_| corrupt("layered checkpoint control offset cannot be represented"))?;
        Ok(Self {
            bytes,
            hash,
            footer_hash,
            footer,
            object_size,
            control_offset,
            control_only: false,
            owned_buffer_bytes: None,
            catalog_objects: BTreeMap::new(),
            visibility: Arc::new(OnceLock::new()),
        })
    }

    /// Decode only the authenticated footer from a range-addressable object.
    ///
    /// The caller supplies the complete object identity and the absolute byte
    /// offset of the fetched footer range. This verifies the footer hash and
    /// every source descriptor without reading the visibility/catalog body.
    pub fn decode_control(
        bytes: Bytes,
        object_size: u64,
        control_offset: u64,
        expected_hash: &str,
        expected_footer_hash: &str,
    ) -> Result<Self> {
        if object_size > MAX_CHECKPOINT_BYTES
            || bytes.is_empty()
            || bytes.len() > MAX_CHECKPOINT_FOOTER_BYTES + TRAILER_BYTES
        {
            return Err(corrupt("layered checkpoint control range is out of bounds"));
        }
        validate_content_hash(
            expected_hash,
            "layered checkpoint hash",
            "capsule-protocol layered checkpoint",
        )?;
        validate_content_hash(
            expected_footer_hash,
            "layered checkpoint footer hash",
            "capsule-protocol layered checkpoint",
        )?;
        let (footer, relative_start, footer_hash) = decode_checkpoint_footer(&bytes)?;
        if footer_hash != expected_footer_hash {
            return Err(corrupt(
                "layered checkpoint control footer hash does not match its pointer",
            ));
        }
        let footer_start = control_offset
            .checked_add(
                u64::try_from(relative_start)
                    .map_err(|_| corrupt("layered checkpoint footer offset overflows"))?,
            )
            .ok_or_else(|| corrupt("layered checkpoint footer offset overflows"))?;
        let control_end = control_offset
            .checked_add(
                u64::try_from(bytes.len())
                    .map_err(|_| corrupt("layered checkpoint control size overflows"))?,
            )
            .ok_or_else(|| corrupt("layered checkpoint control range overflows"))?;
        if control_end != object_size || footer_start < control_offset {
            return Err(corrupt(
                "layered checkpoint control range does not end at the object",
            ));
        }
        validate_checkpoint_footer(&footer, footer_start, object_size)?;
        Ok(Self {
            bytes: Bytes::new(),
            hash: expected_hash.to_owned(),
            footer_hash,
            footer,
            object_size,
            control_offset: footer_start,
            control_only: true,
            owned_buffer_bytes: None,
            catalog_objects: BTreeMap::new(),
            visibility: Arc::new(OnceLock::new()),
        })
    }

    /// Capture lazy visibility roots authenticated by this checkpoint footer.
    #[cfg(feature = "storage")]
    pub fn visibility_reader(
        &self,
        layout: &crab_storage::StoreLayout<crab_storage::Store>,
        maximum: u64,
    ) -> Result<Option<LayeredVisibilityReader>> {
        let Some(descriptor) = &self.footer.visibility_pages else {
            return Ok(None);
        };
        let section = self
            .footer
            .sections
            .iter()
            .find(|section| section.kind == CapsuleSectionKind::VisibilityOrdinalSnapshot)
            .ok_or_else(|| corrupt("checkpoint visibility pages have no section"))?;
        let range = PackRange::from_parts(section.offset, section.length, section.blake3.clone())?;
        LayeredVisibilityReader::new(
            layout,
            &self.hash,
            range,
            descriptor.clone(),
            self.footer.sources.clone(),
            maximum,
        )
        .map(Some)
    }

    /// Capture catalog page roots without reading the checkpoint catalog body.
    #[cfg(feature = "storage")]
    pub fn pointer_catalog_lookup(
        &self,
        layout: &crab_storage::StoreLayout<crab_storage::Store>,
        maximum: u64,
    ) -> Result<super::PointerCatalogLookup> {
        self.footer.catalog.as_ref().map_or_else(
            || Ok(super::PointerCatalogLookup::empty(maximum)),
            |catalog| catalog.lookup(layout, maximum),
        )
    }

    /// Return the complete checkpoint bytes.
    #[must_use]
    pub fn bytes(&self) -> &Bytes {
        &self.bytes
    }

    /// Return the absolute offset of the authenticated footer/control range.
    #[must_use]
    pub const fn control_offset(&self) -> u64 {
        self.control_offset
    }

    /// Return the length of the authenticated footer/control range.
    #[must_use]
    pub const fn control_size(&self) -> u64 {
        self.object_size.saturating_sub(self.control_offset)
    }

    /// Return whether this value contains only the authenticated footer.
    #[must_use]
    pub const fn is_control_only(&self) -> bool {
        self.control_only
    }

    /// Drop materialized bodies and caches while retaining validated control metadata.
    #[must_use]
    pub fn into_control_only(mut self) -> Self {
        self.bytes = Bytes::new();
        self.owned_buffer_bytes = None;
        self.control_only = true;
        self.catalog_objects.clear();
        self.visibility = Arc::new(OnceLock::new());
        self
    }

    /// Conservatively charge encoded buffers, footer data and decoded visibility.
    ///
    /// Only locally built checkpoints have a known backing-buffer allocation;
    /// decoded inputs may be small slices retaining much larger buffers. This
    /// retention estimate does not replace pointer or visibility authentication.
    #[must_use]
    pub fn retained_metadata_bytes(&self) -> Option<usize> {
        let owned_buffer_bytes = self.owned_buffer_bytes?;
        if self.control_only {
            return None;
        }
        let visibility = if self
            .footer
            .sections
            .iter()
            .any(|section| section.kind == CapsuleSectionKind::VisibilityOrdinalSnapshot)
        {
            self.cached_visibility_bytes()?
        } else {
            0
        };
        let control: usize = self.control_size().try_into().ok()?;
        let mut bytes = std::mem::size_of::<Self>()
            .saturating_add(owned_buffer_bytes)
            .saturating_add(control.saturating_mul(4))
            .saturating_add(visibility);
        if !self.catalog_objects.is_empty() {
            bytes = bytes.saturating_add(1024);
        }
        for object in self.catalog_objects.values() {
            bytes = bytes
                .saturating_add(256)
                .saturating_add(object.len().saturating_mul(2));
        }
        Some(bytes)
    }

    /// Verify every identity field of the root's authenticated checkpoint pointer.
    pub fn matches_pointer(&self, pointer: &super::CheckpointPointer) -> Result<bool> {
        Ok(pointer.format() == self.footer.version
            && self.hash() == pointer.hash()
            && self.object_size == pointer.size()
            && self.control_offset() == pointer.control_offset()
            && self.control_size() == pointer.control_size()
            && self.footer_hash() == pointer.footer_hash()
            && self.footer.ref_heads.as_ref() == pointer.ref_heads.as_ref()
            && self.covered_generation() == pointer.covered_generation()
            && self.covered_root_digest() == pointer.covered_root_digest()
            && self.pack_count()? == pointer.pack_count()
            && self.object_count()? == pointer.object_count())
    }

    /// Return the immutable checkpoint hash.
    #[must_use]
    pub fn hash(&self) -> &str {
        &self.hash
    }

    /// Return the authenticated footer hash.
    #[must_use]
    pub fn footer_hash(&self) -> &str {
        &self.footer_hash
    }

    /// Return the covered root generation.
    #[must_use]
    pub const fn covered_generation(&self) -> u64 {
        self.footer.covered_generation
    }

    /// Return the exact root digest covered by this checkpoint.
    #[must_use]
    pub fn covered_root_digest(&self) -> &str {
        &self.footer.covered_root_digest
    }

    /// Return every physical pack source in stable order.
    #[must_use]
    pub fn sources(&self) -> &[PackSourceDescriptor] {
        &self.footer.sources
    }

    /// Return the number of physical sources.
    #[must_use]
    pub fn source_count(&self) -> usize {
        self.footer.sources.len()
    }

    /// Return the number of pack members.
    pub fn pack_count(&self) -> Result<u32> {
        self.footer.sources.iter().try_fold(0_u32, |total, source| {
            total
                .checked_add(
                    u32::try_from(source.members().len())
                        .map_err(|_| corrupt("layered checkpoint pack member count overflowed"))?,
                )
                .ok_or_else(|| corrupt("layered checkpoint pack member count overflowed"))
        })
    }

    /// Return the number of declared Git objects.
    pub fn object_count(&self) -> Result<u64> {
        self.footer.sources.iter().try_fold(0_u64, |total, source| {
            total
                .checked_add(source.object_count()?)
                .ok_or_else(|| corrupt("layered checkpoint object count overflowed"))
        })
    }

    /// Return the compact cold-clone proof for the complete visibility set.
    #[must_use]
    pub fn cold_clone_object_set_digest(&self) -> Option<&str> {
        self.footer.cold_clone_object_set_digest.as_deref()
    }

    /// Return the object count covered by the compact cold-clone proof.
    #[must_use]
    pub const fn cold_clone_object_count(&self) -> Option<u64> {
        self.footer.cold_clone_object_count
    }

    /// Return the bounded authenticated transition suffix available to a
    /// control-only incremental fetch.
    #[must_use]
    pub fn visibility_transitions(
        &self,
    ) -> &BTreeMap<String, Vec<GitVisibilityCheckpointTransition>> {
        &self.footer.visibility_transitions
    }

    /// Return the verified ordinal proof shared by immutable checkpoint clones.
    pub fn visibility_ordinal_snapshot(&self) -> Result<Option<&LayeredVisibilitySnapshot>> {
        if let Some(snapshot) = self.visibility.get() {
            return Ok(Some(snapshot));
        }
        let Some(section) = self.section(CapsuleSectionKind::VisibilityOrdinalSnapshot)? else {
            return Ok(None);
        };
        if Some(&visibility_pages::Descriptor::decode(&section)?)
            != self.footer.visibility_pages.as_ref()
        {
            return Err(corrupt(
                "checkpoint body roots differ from its authenticated footer",
            ));
        }
        let snapshot = LayeredVisibilitySnapshot::decode(&section)?;
        for member in snapshot.member_admission().unwrap_or_default() {
            member.validate_sources(self.sources())?;
        }
        Ok(Some(self.visibility.get_or_init(|| snapshot)))
    }

    /// Return resident bytes of an already verified visibility proof without decoding it.
    #[must_use]
    pub fn cached_visibility_bytes(&self) -> Option<usize> {
        self.visibility
            .get()
            .map(LayeredVisibilitySnapshot::retained_bytes)
    }

    /// Decode visibility bound to this source inventory and the caller's Git identity.
    pub fn visibility_index(
        &self,
        generation: u64,
        pack_index_hash: &str,
        git_validation_digest: &str,
    ) -> Result<Option<GitVisibilityIndex>> {
        if let Some(snapshot) = self.visibility_ordinal_snapshot()? {
            return snapshot
                .to_index(
                    generation,
                    pack_index_hash,
                    git_validation_digest,
                    &source_catalog_digest(self.sources())?,
                )
                .map(Some);
        }
        Ok(None)
    }

    /// Transfer a complete verified visibility index out of an owned checkpoint.
    ///
    /// An unshared decoded cache moves into the index instead of retaining a
    /// second proof during ref edits. Shared checkpoint clones retain their
    /// immutable cache. The authenticated body remains available for later reads.
    pub fn take_visibility_index(
        &mut self,
        generation: u64,
        pack_index_hash: &str,
        git_validation_digest: &str,
    ) -> Result<Option<GitVisibilityIndex>> {
        if self.visibility_ordinal_snapshot()?.is_none() {
            return Ok(None);
        }
        let digest = source_catalog_digest(self.sources())?;
        if let Some(snapshot) = Arc::get_mut(&mut self.visibility).and_then(OnceLock::take) {
            return snapshot
                .into_index(generation, pack_index_hash, git_validation_digest, &digest)
                .map(Some);
        }
        self.visibility_index(generation, pack_index_hash, git_validation_digest)
    }

    fn section(&self, kind: CapsuleSectionKind) -> Result<Option<Bytes>> {
        if self.control_only {
            return Err(corrupt(
                "layered checkpoint section is unavailable in a control-only view",
            ));
        }
        let matches = self
            .footer
            .sections
            .iter()
            .filter(|section| section.kind == kind);
        let mut matches = matches.peekable();
        let Some(section) = matches.next() else {
            return Ok(None);
        };
        if matches.next().is_some() {
            return Err(corrupt("layered checkpoint repeats a control section"));
        }
        let start = usize::try_from(section.offset)
            .map_err(|_| corrupt("layered checkpoint section offset overflowed"))?;
        let end = section
            .offset
            .checked_add(section.length)
            .and_then(|value| usize::try_from(value).ok())
            .ok_or_else(|| corrupt("layered checkpoint section end overflowed"))?;
        self.bytes
            .get(start..end)
            .filter(|bytes| blake3::hash(bytes).to_hex().as_str() == section.blake3)
            .map(|_| self.bytes.slice(start..end))
            .ok_or_else(|| corrupt("layered checkpoint control section hash does not match"))
            .map(Some)
    }
}

fn append_range(body: &mut Vec<u8>, bytes: &Bytes) -> Result<PackRange> {
    let offset = u64::try_from(body.len())
        .map_err(|_| contract_error("pack layer offset cannot be represented"))?;
    body.extend_from_slice(bytes);
    PackRange::new(offset, bytes)
}

fn append_section(
    body: &mut Vec<u8>,
    sections: &mut Vec<LayerSectionLocation>,
    kind: CapsuleSectionKind,
    bytes: Bytes,
) -> Result<()> {
    if bytes.is_empty() {
        return Err(contract_error(
            "layered checkpoint sections must not be empty",
        ));
    }
    let offset = u64::try_from(body.len())
        .map_err(|_| contract_error("layered checkpoint section offset overflowed"))?;
    let length = u64::try_from(bytes.len())
        .map_err(|_| contract_error("layered checkpoint section length overflowed"))?;
    body.extend_from_slice(&bytes);
    sections.push(LayerSectionLocation {
        kind,
        offset,
        length,
        blake3: blake3::hash(&bytes).to_hex().to_string(),
    });
    Ok(())
}

fn decode_layer_footer(bytes: &[u8]) -> Result<(LayerFooter, usize, String)> {
    let (footer_bytes, footer_start, footer_hash) =
        decode_trailer(bytes, LAYER_MAGIC, MAX_LAYER_FOOTER_BYTES)?;
    let footer: LayerFooter = serde_json::from_slice(footer_bytes)
        .map_err(|source| corrupt(format!("pack layer footer is invalid JSON: {source}")))?;
    Ok((footer, footer_start, footer_hash))
}

fn decode_checkpoint_footer(bytes: &[u8]) -> Result<(CheckpointFooter, usize, String)> {
    let (footer_bytes, footer_start, footer_hash) =
        decode_trailer(bytes, CHECKPOINT_MAGIC, MAX_CHECKPOINT_FOOTER_BYTES)?;
    let footer: CheckpointFooter = serde_json::from_slice(footer_bytes).map_err(|source| {
        corrupt(format!(
            "layered checkpoint footer is invalid JSON: {source}"
        ))
    })?;
    if footer.version != CHECKPOINT_VERSION {
        return Err(corrupt("checkpoint footer and trailer versions differ"));
    }
    Ok((footer, footer_start, footer_hash))
}

fn decode_trailer<'a>(
    bytes: &'a [u8],
    magic: &[u8; 8],
    max_footer: usize,
) -> Result<(&'a [u8], usize, String)> {
    if bytes.len() < TRAILER_BYTES || &bytes[bytes.len() - magic.len()..] != magic {
        return Err(corrupt(
            "layered object is shorter than or has an invalid trailer",
        ));
    }
    let trailer = bytes.len() - TRAILER_BYTES;
    let footer_length = u64::from_be_bytes(
        bytes[trailer..trailer + 8]
            .try_into()
            .map_err(|_| corrupt("layered footer length is truncated"))?,
    );
    let footer_length = usize::try_from(footer_length)
        .map_err(|_| corrupt("layered footer length cannot be represented"))?;
    if footer_length == 0 || footer_length > max_footer || footer_length > trailer {
        return Err(corrupt("layered footer length is out of bounds"));
    }
    let footer_start = trailer - footer_length;
    let footer_bytes = &bytes[footer_start..trailer];
    let footer_hash = blake3::hash(footer_bytes).to_hex().to_string();
    let expected = blake3::Hash::from_bytes(
        bytes[trailer + 8..trailer + 40]
            .try_into()
            .map_err(|_| corrupt("layered footer hash is truncated"))?,
    )
    .to_hex()
    .to_string();
    if footer_hash != expected {
        return Err(corrupt("layered footer hash does not match"));
    }
    Ok((footer_bytes, footer_start, footer_hash))
}

fn validate_layer_footer(footer: &LayerFooter, footer_start: u64, object_size: u64) -> Result<()> {
    if footer.version != LAYER_VERSION || footer.control_offset >= object_size {
        return Err(corrupt("pack layer footer shape is invalid"));
    }
    if footer.control_offset > footer_start {
        return Err(corrupt("pack layer control offset is invalid"));
    }
    footer.member.validate(object_size, 0)?;
    if footer.member.pack().end()? > footer.control_offset
        || footer.member.index().end()? > footer_start
        || footer.member.reverse_index().end()? > footer_start
        || footer.member.locator().end()? > footer_start
    {
        return Err(corrupt("pack layer member overlaps its control suffix"));
    }
    Ok(())
}

fn validate_checkpoint_footer(
    footer: &CheckpointFooter,
    footer_start: u64,
    object_size: u64,
) -> Result<()> {
    if checkpoint_maximum_bytes(footer.version).is_none_or(|maximum| object_size > maximum)
        || footer.sources.is_empty()
        || footer.sources.len() > MAX_PHYSICAL_SOURCES
        || footer.control_offset != 0
    {
        return Err(corrupt("layered checkpoint footer shape is invalid"));
    }
    validate_content_hash(
        &footer.covered_root_digest,
        "layered checkpoint covered root digest",
        "capsule-protocol layered checkpoint",
    )?;
    if let Some(digest) = &footer.cold_clone_object_set_digest {
        validate_content_hash(
            digest,
            "layered checkpoint cold-clone object-set digest",
            "capsule-protocol layered checkpoint",
        )?;
    }
    if matches!(
        (
            footer.cold_clone_object_set_digest.as_ref(),
            footer.cold_clone_object_count,
        ),
        (Some(_), None) | (None, Some(_))
    ) {
        return Err(corrupt(
            "layered checkpoint cold-clone proof has an incomplete object-set commitment",
        ));
    }
    let sections = footer
        .sections
        .iter()
        .filter(|section| section.kind == CapsuleSectionKind::VisibilityOrdinalSnapshot)
        .collect::<Vec<_>>();
    match (&footer.visibility_pages, sections.as_slice()) {
        (Some(descriptor), [section]) => {
            descriptor.validate(section.length)?;
            if descriptor.catalog_digest != source_catalog_digest(&footer.sources)?
                || footer.cold_clone_object_count != Some(u64::from(descriptor.object_count))
            {
                return Err(corrupt(
                    "checkpoint visibility roots differ from their captured inventory",
                ));
            }
        }
        (None, []) => {}
        _ => {
            return Err(corrupt(
                "checkpoint visibility section and footer roots differ",
            ));
        }
    }
    if let Some(catalog) = &footer.catalog {
        catalog.validate()?;
    }
    let mut expected_offset = 0_u64;
    for section in &footer.sections {
        if !matches!(section.kind, CapsuleSectionKind::VisibilityOrdinalSnapshot) {
            return Err(corrupt("checkpoint section kind is retired or unsupported"));
        }
        validate_content_hash(
            &section.blake3,
            "layered checkpoint section hash",
            "capsule-protocol layered checkpoint",
        )?;
        let end = section
            .offset
            .checked_add(section.length)
            .ok_or_else(|| corrupt("layered checkpoint section range overflowed"))?;
        if section.length == 0 || section.offset != expected_offset || end > footer_start {
            return Err(corrupt("layered checkpoint sections are not canonical"));
        }
        expected_offset = end;
    }
    if let Some(pointer) = &footer.ref_heads {
        pointer.validate(footer_start)?;
        if expected_offset != pointer.range.offset() {
            return Err(corrupt(
                "checkpoint ref-head cache is not contiguous with its sections",
            ));
        }
        expected_offset = footer_start;
    }
    if expected_offset != footer_start {
        return Err(corrupt("layered checkpoint sections do not cover its body"));
    }
    validate_source_inventory(&footer.sources)?;
    for source in &footer.sources {
        source.validate()?;
        if source.object_size() == 0 {
            return Err(corrupt("layered checkpoint source size is invalid"));
        }
    }
    if object_size <= footer_start {
        return Err(corrupt("layered checkpoint object is truncated"));
    }
    GitVisibilityIndex::validate_checkpoint_history(&footer.visibility_transitions).map_err(
        |error| {
            corrupt(format!(
                "layered checkpoint visibility transitions: {error}"
            ))
        },
    )?;
    Ok(())
}

fn validate_source_inventory(sources: &[PackSourceDescriptor]) -> Result<()> {
    let mut identities = std::collections::BTreeSet::new();
    for source in sources {
        if !identities.insert(source.object_hash()) {
            return Err(corrupt("layered checkpoint repeats a source identity"));
        }
    }
    Ok(())
}

fn contract_error(reason: impl Into<String>) -> MetadataError {
    MetadataError::CapsuleContract {
        record: "capsule-protocol layered pack",
        reason: reason.into(),
    }
}

fn corrupt(reason: impl Into<String>) -> MetadataError {
    MetadataError::CorruptObject {
        path: "capsule-protocol layered pack".to_owned(),
        reason: reason.into(),
    }
}

#[cfg(test)]
mod tests;
