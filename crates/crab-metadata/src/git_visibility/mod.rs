//! Immutable Git object visibility proofs for upload-pack admission.
//!
//! The manifest names refs and the pack index names storage. Neither one is
//! sufficient to authorize an arbitrary object ID: upload-pack also needs the
//! complete object closure of the refs visible to the caller. This module
//! stores that closure in one generation-bound, immutable object.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::error::{MetadataError, Result};
use crate::manifests::Manifest;

mod bitmap_remap;
mod object_set;
use bitmap_remap::BitmapRemap;
pub use object_set::{GitVisibilityDictionary, GitVisibilityObjects, VISIBILITY_CHUNK_BYTES};

/// Current serialized visibility-index format.
pub const GIT_VISIBILITY_INDEX_VERSION: u32 = 1;

/// Maximum serialized proof accepted from object storage.
///
/// A shared proof's two-way dictionary costs 48 bytes per object, so this
/// fits the object limit below with room left for per-ref memberships.
pub const MAX_GIT_VISIBILITY_INDEX_BYTES: u64 = 512 * 1024 * 1024;

pub(crate) const MAX_GIT_VISIBILITY_REFS: usize = 100_000;
/// Maximum number of distinct Git objects in one visibility proof dictionary.
pub const MAX_GIT_VISIBILITY_OBJECTS: u64 = 10_000_000;

/// Maximum number of distinct Git objects built synchronously on a push or repair path.
pub const MAX_SYNCHRONOUS_GIT_VISIBILITY_OBJECTS: u64 = 100_000;

/// Current serialized ref-update evidence format.
pub const GIT_VISIBILITY_EDIT_VERSION: u32 = 1;

/// Immutable visibility delta published before one ref update becomes visible.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct GitVisibilityEdit {
    /// Schema version of this object.
    pub version: u32,
    /// Tip whose closure this evidence extends, if one exists. Another ref can
    /// supply it, see [`Self::borrows`].
    pub old_oid: Option<String>,
    /// Ref tip made visible by the update.
    pub new_oid: String,
    /// Whether `added` is the complete new closure rather than a delta.
    pub replaces: bool,
    /// Objects added to the prior closure, or the complete replacement closure.
    pub added: GitVisibilityObjects,
    /// Objects removed from the prior closure. Empty for replacement evidence.
    pub removed: GitVisibilityObjects,
    /// Whether `old_oid` is exactly the tip of another ref, not the old tip of its
    /// own: a new branch then records only how it differs from the branch it starts
    /// from. A closure belongs to its tip, so it stays valid when that ref moves on.
    ///
    /// Release v2.0.0-alpha.2 takes any closure that contains `old_oid` as the base
    /// of a new branch. This field makes it refuse the evidence instead.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub borrows: bool,
}

/// Whether evidence that starts at `old_oid` fits an edit of `expected_old`.
///
/// It extends the closure of its own ref, or else it has to say that it borrows.
pub(crate) fn extends(expected_old: Option<&str>, old_oid: Option<&str>, borrows: bool) -> bool {
    borrows != (old_oid == expected_old)
}

impl GitVisibilityEdit {
    /// Return the tip of another ref whose closure this evidence extends.
    #[must_use]
    pub fn borrowed_base(&self) -> Option<&str> {
        self.old_oid.as_deref().filter(|_| self.borrows)
    }

    /// Whether this evidence names a closure that an edit of `expected_old` can extend.
    #[must_use]
    pub fn extends(&self, expected_old: Option<&str>) -> bool {
        extends(expected_old, self.old_oid.as_deref(), self.borrows)
    }

    /// Build normalized evidence from complete old and new closures.
    #[must_use]
    pub fn delta(
        old_oid: Option<String>,
        new_oid: String,
        old: &BTreeSet<String>,
        new: &BTreeSet<String>,
    ) -> Self {
        Self {
            version: GIT_VISIBILITY_EDIT_VERSION,
            old_oid,
            new_oid,
            replaces: false,
            added: new.difference(old).cloned().collect::<Vec<_>>().into(),
            removed: old.difference(new).cloned().collect::<Vec<_>>().into(),
            borrows: false,
        }
    }

    /// Build normalized evidence from exact added and removed object sets.
    #[must_use]
    pub fn from_delta_objects(
        old_oid: Option<String>,
        new_oid: String,
        mut added: Vec<String>,
        mut removed: Vec<String>,
    ) -> Self {
        added.sort_unstable();
        added.dedup();
        removed.sort_unstable();
        removed.dedup();
        Self {
            version: GIT_VISIBILITY_EDIT_VERSION,
            old_oid,
            new_oid,
            replaces: false,
            added: added.into(),
            removed: removed.into(),
            borrows: false,
        }
    }

    /// Build normalized evidence that replaces an unavailable prior closure.
    #[must_use]
    pub fn replacement(old_oid: Option<String>, new_oid: String, new: &BTreeSet<String>) -> Self {
        Self::from_replacement_objects(old_oid, new_oid, new.iter().cloned().collect())
    }

    /// Build normalized replacement evidence from a complete object list.
    #[must_use]
    pub fn from_replacement_objects(
        old_oid: Option<String>,
        new_oid: String,
        mut added: Vec<String>,
    ) -> Self {
        added.sort_unstable();
        added.dedup();
        Self {
            version: GIT_VISIBILITY_EDIT_VERSION,
            old_oid,
            new_oid,
            replaces: true,
            added: added.into(),
            removed: Vec::new().into(),
            borrows: false,
        }
    }

    /// Validate the evidence before applying it to authorization state.
    pub fn validate(&self) -> Result<()> {
        if self.version != GIT_VISIBILITY_EDIT_VERSION {
            return Err(corrupt("visibility edit version is unsupported"));
        }
        if let Some(old_oid) = &self.old_oid {
            validate_oid(old_oid)?;
        }
        validate_oid(&self.new_oid)?;
        if self.borrows && (self.replaces || self.old_oid.is_none()) {
            return Err(corrupt("visibility edit borrows no closure"));
        }
        if self.replaces && !self.removed.is_empty() {
            return Err(corrupt(
                "replacement visibility edit cannot contain removed objects",
            ));
        }
        let object_count = self
            .added
            .len()
            .checked_add(self.removed.len())
            .and_then(|count| u64::try_from(count).ok())
            .ok_or_else(|| corrupt("visibility edit object count overflows"))?;
        if object_count > MAX_GIT_VISIBILITY_OBJECTS {
            return Err(corrupt("visibility edit contains too many objects"));
        }
        self.added.validate("added")?;
        self.removed.validate("removed")?;
        if !self.added.is_disjoint(&self.removed) {
            return Err(corrupt("visibility edit adds and removes the same object"));
        }
        if self.replaces && !self.added.contains(&self.new_oid) {
            return Err(corrupt("visibility edit does not add its new ref tip"));
        }
        Ok(())
    }

    /// Apply this evidence to an existing ref closure.
    pub fn apply(&self, prior: Option<&[String]>) -> Result<Vec<String>> {
        self.validate()?;
        if !self.replaces && self.old_oid.is_some() && prior.is_none() {
            return Err(corrupt("visibility delta has no prior ref closure"));
        }
        if !self.replaces
            && let Some(old_oid) = &self.old_oid
            && prior.is_none_or(|objects| objects.binary_search(old_oid).is_err())
        {
            return Err(corrupt(
                "visibility delta prior closure does not contain its old ref tip",
            ));
        }
        let mut objects = if self.replaces {
            BTreeSet::new()
        } else {
            prior
                .into_iter()
                .flatten()
                .cloned()
                .collect::<BTreeSet<_>>()
        };
        for oid in &self.removed {
            if !objects.remove(oid) {
                return Err(corrupt(
                    "visibility edit removes an object outside the prior closure",
                ));
            }
        }
        objects.extend(self.added.iter().cloned());
        if objects.len() as u64 > MAX_GIT_VISIBILITY_OBJECTS {
            return Err(corrupt("visibility edit result contains too many objects"));
        }
        if !objects.contains(&self.new_oid) {
            return Err(corrupt(
                "visibility edit result does not contain its new ref tip",
            ));
        }
        Ok(objects.into_iter().collect())
    }
}

fn validate_sorted_oids<'a>(
    objects: impl IntoIterator<Item = &'a String>,
    field: &str,
) -> Result<()> {
    let mut previous: Option<&str> = None;
    for object in objects {
        validate_oid(object)?;
        if previous.is_some_and(|value| value >= object.as_str()) {
            return Err(corrupt(format!(
                "visibility edit {field} objects must be sorted and deduplicated"
            )));
        }
        previous = Some(object.as_str());
    }
    Ok(())
}

/// Binary SHA-1 object identity used by a visibility proof.
pub type GitVisibilityOid = [u8; 20];

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum GitVisibilityClosure {
    Sparse(Vec<u32>),
    // Captured snapshots share immutable membership bytes. Ref edits and
    // dictionary growth detach only the buffers they actually change.
    Bitmap(Arc<Vec<u8>>),
}

const MAX_VISIBILITY_TRANSITIONS_PER_REF: usize = 64;
const MAX_VISIBILITY_HISTORY_TRANSITIONS_PER_REF: usize = 1_000_000;
// A checkpoint footer must bridge the largest scheduled incremental-fetch
// interval without retaining the unbounded history body. Keep this separate
// from the small direct-transition cache used by the hot in-memory planner.
pub(crate) const MAX_CHECKPOINT_FOOTER_TRANSITIONS_PER_REF: usize = 512;

/// How one ref grew between two of its tips.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitVisibilityStep {
    /// The older tip.
    pub from: GitVisibilityOid,
    /// The newer tip, which reaches all that the older one does.
    pub to: GitVisibilityOid,
    /// Exactly what only the newer tip reaches.
    pub added: Vec<GitVisibilityOid>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct GitVisibilityTransition {
    from_oid: GitVisibilityOid,
    to_oid: GitVisibilityOid,
    objects: GitVisibilityClosure,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitVisibilityCheckpointTransition {
    /// Ref tip before this authenticated fast-forward transition.
    pub from_oid: String,
    /// Ref tip after this authenticated fast-forward transition.
    pub to_oid: String,
    /// Objects newly admitted by this transition.
    pub objects: Vec<String>,
}

impl GitVisibilityClosure {
    pub(crate) fn from_positions(positions: Vec<u32>, object_count: usize) -> Result<Self> {
        let bitmap_len = object_count.div_ceil(8);
        if bitmap_len >= positions.len().saturating_mul(std::mem::size_of::<u32>()) {
            return Ok(Self::Sparse(positions));
        }
        let mut bitmap = vec![0u8; bitmap_len];
        for position in positions {
            let position = usize::try_from(position)
                .map_err(|_| corrupt("visibility closure position cannot be represented"))?;
            let byte = bitmap
                .get_mut(position / 8)
                .ok_or_else(|| corrupt("visibility closure position is outside its dictionary"))?;
            *byte |= 1 << (position % 8);
        }
        Ok(Self::Bitmap(Arc::new(bitmap)))
    }

    pub(crate) fn validate(&self, object_count: usize) -> Result<u64> {
        match self {
            Self::Sparse(positions) => {
                let mut previous = None;
                for position in positions {
                    let raw_position = *position;
                    if previous.is_some_and(|previous| previous >= raw_position) {
                        return Err(corrupt(
                            "visibility closure positions must be sorted and deduplicated",
                        ));
                    }
                    let position = usize::try_from(raw_position).map_err(|_| {
                        corrupt("visibility closure position cannot be represented")
                    })?;
                    if position >= object_count {
                        return Err(corrupt(
                            "visibility closure position is outside its dictionary",
                        ));
                    }
                    previous = Some(raw_position);
                }
                u64::try_from(positions.len())
                    .map_err(|_| corrupt("visibility closure object count cannot be represented"))
            }
            Self::Bitmap(bitmap) => {
                if bitmap.len() != object_count.div_ceil(8) {
                    return Err(corrupt(
                        "visibility closure bitmap length does not match its dictionary",
                    ));
                }
                if let Some(last) = bitmap.last()
                    && !object_count.is_multiple_of(8)
                    && last >> (object_count % 8) != 0
                {
                    return Err(corrupt(
                        "visibility closure bitmap sets a position outside its dictionary",
                    ));
                }
                bitmap.iter().try_fold(0u64, |count, byte| {
                    count
                        .checked_add(u64::from(byte.count_ones()))
                        .ok_or_else(|| corrupt("visibility closure object count overflows"))
                })
            }
        }
    }

    pub(crate) fn contains(&self, position: u32) -> bool {
        match self {
            Self::Sparse(positions) => positions.binary_search(&position).is_ok(),
            Self::Bitmap(bitmap) => usize::try_from(position)
                .ok()
                .and_then(|position| bitmap.get(position / 8).map(|byte| (*byte, position)))
                .is_some_and(|(byte, position)| byte & (1 << (position % 8)) != 0),
        }
    }

    pub(crate) fn len(&self) -> u64 {
        match self {
            Self::Sparse(positions) => u64::try_from(positions.len()).unwrap_or(u64::MAX),
            Self::Bitmap(bitmap) => bitmap.iter().map(|byte| u64::from(byte.count_ones())).sum(),
        }
    }

    fn union_into(&self, union: &mut [u8]) {
        match self {
            Self::Sparse(positions) => {
                for position in positions {
                    if let Ok(position) = usize::try_from(*position)
                        && let Some(byte) = union.get_mut(position / 8)
                    {
                        *byte |= 1 << (position % 8);
                    }
                }
            }
            Self::Bitmap(bitmap) => {
                for (output, input) in union.iter_mut().zip(bitmap.iter()) {
                    *output |= input;
                }
            }
        }
    }

    fn remap(&self, remap: &BitmapRemap<'_>) -> Result<Self> {
        self.validate(remap.ordinals().len())?;
        match self {
            Self::Sparse(positions) => Self::from_positions(
                remap_ordinal_positions(positions.clone(), remap.ordinals())?,
                remap.ordinals().len(),
            ),
            Self::Bitmap(bitmap) => Ok(Self::Bitmap(Arc::new(remap.apply(bitmap)))),
        }
    }

    pub(crate) fn positions(&self) -> Vec<u32> {
        match self {
            Self::Sparse(positions) => positions.clone(),
            Self::Bitmap(bitmap) => bitmap_positions(bitmap),
        }
    }

    fn resize_bitmap(&mut self, bitmap_len: usize) {
        if let Self::Bitmap(bitmap) = self
            && bitmap.len() != bitmap_len
        {
            // Size the final dictionary before detaching a captured bitmap;
            // clone-then-grow retains doubled buffers across dense ref proofs.
            if let Some(values) = Arc::get_mut(bitmap) {
                values.reserve_exact(bitmap_len.saturating_sub(values.len()));
                values.resize(bitmap_len, 0);
            } else {
                let mut resized = Vec::with_capacity(bitmap_len);
                resized.extend_from_slice(&bitmap[..bitmap.len().min(bitmap_len)]);
                resized.resize(bitmap_len, 0);
                *bitmap = Arc::new(resized);
            }
        }
    }

    fn add_positions(&mut self, additions: &[u32], object_count: usize) -> Result<()> {
        self.resize_bitmap(object_count.div_ceil(8));
        if additions.is_empty() {
            return Ok(());
        }
        match self {
            Self::Sparse(positions) => {
                // New dictionary ordinals append after the admitted history.
                // Retain that allocation instead of merging/copying the whole
                // transition for every captured fast-forward control.
                if positions
                    .last()
                    .zip(additions.first())
                    .is_none_or(|(last, first)| last < first)
                {
                    positions.extend_from_slice(additions);
                    return Ok(());
                }
                let mut merged =
                    Vec::with_capacity(positions.len().saturating_add(additions.len()));
                let mut left_index = 0;
                let mut right_index = 0;
                while left_index < positions.len() || right_index < additions.len() {
                    let next = match (
                        positions.get(left_index).copied(),
                        additions.get(right_index).copied(),
                    ) {
                        (Some(left), Some(right)) if left <= right => {
                            left_index += 1;
                            if left == right {
                                right_index += 1;
                            }
                            left
                        }
                        (Some(left), Some(right)) => {
                            right_index += 1;
                            right.min(left)
                        }
                        (Some(left), None) => {
                            left_index += 1;
                            left
                        }
                        (None, Some(right)) => {
                            right_index += 1;
                            right
                        }
                        (None, None) => break,
                    };
                    if merged.last().copied() != Some(next) {
                        merged.push(next);
                    }
                }
                *positions = merged;
            }
            Self::Bitmap(bitmap) => {
                let bitmap = Arc::make_mut(bitmap);
                for position in additions {
                    let position = usize::try_from(*position).map_err(|_| {
                        corrupt("visibility closure position cannot be represented")
                    })?;
                    let byte = bitmap.get_mut(position / 8).ok_or_else(|| {
                        corrupt("visibility closure position is outside its dictionary")
                    })?;
                    *byte |= 1 << (position % 8);
                }
            }
        }
        Ok(())
    }

    fn remove_positions(&mut self, removals: &[u32]) -> Result<()> {
        if removals.is_empty() {
            return Ok(());
        }
        match self {
            Self::Sparse(positions) => {
                for position in removals {
                    let index = positions.binary_search(position).map_err(|_| {
                        corrupt("visibility edit removes an object outside the prior closure")
                    })?;
                    positions.remove(index);
                }
            }
            Self::Bitmap(bitmap) => {
                let bitmap = Arc::make_mut(bitmap);
                for position in removals {
                    let position = usize::try_from(*position).map_err(|_| {
                        corrupt("visibility closure position cannot be represented")
                    })?;
                    let byte = bitmap.get_mut(position / 8).ok_or_else(|| {
                        corrupt("visibility edit removes an object outside the prior closure")
                    })?;
                    let mask = 1 << (position % 8);
                    if *byte & mask == 0 {
                        return Err(corrupt(
                            "visibility edit removes an object outside the prior closure",
                        ));
                    }
                    *byte &= !mask;
                }
            }
        }
        Ok(())
    }
}

/// Complete ref-rooted Git object visibility proof for one repository snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitVisibilityIndex {
    /// Schema version of this object.
    pub version: u32,
    /// Manifest generation this proof describes.
    pub generation: u64,
    /// Pack-index hash this proof was built against.
    pub pack_index_hash: String,
    /// Digest binding the complete manifest Git state described by this proof.
    pub git_validation_digest: String,
    objects: Vec<GitVisibilityOid>,
    positions: HashMap<GitVisibilityOid, u32>,
    refs: BTreeMap<String, GitVisibilityClosure>,
    transitions: BTreeMap<String, Vec<GitVisibilityTransition>>,
    incremental_history: BTreeMap<String, Vec<GitVisibilityTransition>>,
    /// Closures of the exact tips that evidence for other refs borrows. One
    /// reconciliation keeps and drops them. Stored proofs never have them.
    bases: BTreeMap<GitVisibilityOid, Option<GitVisibilityClosure>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct GitCatalogVisibilityTransition {
    from_ordinal: u32,
    to_ordinal: u32,
    objects: GitVisibilityClosure,
}

/// Ordinal transition fields used by compact capsule visibility proofs.
///
/// The capsule protocol owns the wire encoding; this crate only exposes the
/// validated in-memory representation so the OID dictionary is not expanded
/// into repeated hexadecimal strings on every ref transition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GitVisibilityOrdinalTransition {
    pub(crate) from_ordinal: u32,
    pub(crate) to_ordinal: u32,
    pub(crate) objects: Vec<u32>,
}

pub(crate) struct GitVisibilityOrdinalParts {
    pub(crate) objects: Vec<GitVisibilityOid>,
    pub(crate) remap: Vec<u32>,
    pub(crate) refs: BTreeMap<String, GitVisibilityClosure>,
    pub(crate) transitions: BTreeMap<String, Vec<GitVisibilityOrdinalTransition>>,
    pub(crate) incremental_history: BTreeMap<String, Vec<GitVisibilityOrdinalTransition>>,
}

/// Catalog-bound visibility proof that keeps the large OID dictionary lazy.
///
/// Catalog-bound v1 proofs store ref closures as catalog ordinals. This view validates and
/// queries those closures without reading every ordinal-to-OID row. Callers
/// resolve only the ordinals selected for one operation through the pinned
/// catalog session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitCatalogVisibilityIndex {
    /// Schema version of this object.
    pub version: u32,
    /// Manifest generation this proof describes.
    pub generation: u64,
    /// Pack-index hash this proof was built against.
    pub pack_index_hash: String,
    /// Digest binding the complete manifest Git state described by this proof.
    pub git_validation_digest: String,
    /// Digest naming the exact immutable catalog checkpoint.
    pub catalog_digest: String,
    /// Number of dense ordinals in the bound catalog.
    pub object_count: u64,
    refs: BTreeMap<String, GitVisibilityClosure>,
    transitions: BTreeMap<String, Vec<GitCatalogVisibilityTransition>>,
    incremental_history: BTreeMap<String, Vec<GitCatalogVisibilityTransition>>,
}

impl GitCatalogVisibilityIndex {
    #[cfg(feature = "remote-index")]
    fn from_parts(
        generation: u64,
        pack_index_hash: String,
        git_validation_digest: String,
        catalog_digest: String,
        object_count: u64,
        refs: BTreeMap<String, GitVisibilityClosure>,
        transitions: BTreeMap<String, Vec<GitCatalogVisibilityTransition>>,
        incremental_history: BTreeMap<String, Vec<GitCatalogVisibilityTransition>>,
    ) -> Result<Self> {
        let index = Self {
            version: GIT_VISIBILITY_INDEX_VERSION,
            generation,
            pack_index_hash,
            git_validation_digest,
            catalog_digest,
            object_count,
            refs,
            transitions,
            incremental_history,
        };
        index.validate()?;
        Ok(index)
    }

    /// Validate the ordinal proof without opening the catalog dictionary.
    pub fn validate(&self) -> Result<()> {
        if self.version != GIT_VISIBILITY_INDEX_VERSION {
            return Err(corrupt("visibility index version is unsupported"));
        }
        validate_hash(&self.pack_index_hash, "pack index hash")?;
        validate_hash(&self.git_validation_digest, "Git validation digest")?;
        validate_hash(&self.catalog_digest, "Git object catalog digest")?;
        let object_count = usize::try_from(self.object_count)
            .map_err(|_| corrupt("Git object catalog count cannot be represented"))?;
        if self.object_count > MAX_GIT_VISIBILITY_OBJECTS {
            return Err(corrupt(
                "visibility object dictionary contains too many objects",
            ));
        }
        if self.refs.len() > MAX_GIT_VISIBILITY_REFS {
            return Err(corrupt("visibility index contains too many refs"));
        }
        for (name, closure) in &self.refs {
            validate_ref_name(name)?;
            closure.validate(object_count)?;
        }
        validate_catalog_transitions(
            &self.refs,
            &self.transitions,
            object_count,
            MAX_VISIBILITY_TRANSITIONS_PER_REF,
            "visibility transitions",
        )?;
        validate_catalog_transitions(
            &self.refs,
            &self.incremental_history,
            object_count,
            MAX_VISIBILITY_HISTORY_TRANSITIONS_PER_REF,
            "incremental visibility history",
        )?;
        Ok(())
    }

    #[cfg(feature = "remote-index")]
    /// Return the exact catalog checkpoint identity bound to this proof.
    pub fn catalog_identity(&self) -> Result<crate::git_object_locator::GitObjectCatalogIdentity> {
        Ok(crate::git_object_locator::GitObjectCatalogIdentity {
            generation: self.generation,
            pack_index_hash: crab_xet::hash::MerkleHash::from_hex(&self.pack_index_hash)
                .map_err(|_| corrupt("invalid pack index hash"))?,
            object_count: self.object_count,
            catalog_digest: crab_xet::hash::MerkleHash::from_hex(&self.catalog_digest)
                .map_err(|_| corrupt("invalid catalog digest"))?,
        })
    }

    /// Return the number of refs in this proof.
    #[must_use]
    pub fn ref_count(&self) -> usize {
        self.refs.len()
    }

    /// Return whether this proof contains the named ref.
    #[must_use]
    pub fn contains_ref(&self, name: &str) -> bool {
        self.refs.contains_key(name)
    }

    /// Return whether one ref closure contains a catalog ordinal.
    #[must_use]
    pub fn contains_ordinal_in_ref(&self, name: &str, ordinal: u32) -> bool {
        self.refs
            .get(name)
            .is_some_and(|closure| closure.contains(ordinal))
    }

    /// Return whether an ordinal is reachable from one visible ref.
    #[must_use]
    pub fn contains_ordinal_for_refs<'a, I>(&self, refs: I, ordinal: u32) -> bool
    where
        I: IntoIterator<Item = &'a str>,
    {
        refs.into_iter()
            .any(|name| self.contains_ordinal_in_ref(name, ordinal))
    }

    /// Return the union of objects rooted at the supplied refs as ordinals.
    #[must_use]
    pub fn ordinals_for_refs<'a, I>(&self, refs: I) -> Vec<u32>
    where
        I: IntoIterator<Item = &'a str>,
    {
        bitmap_positions(&self.union_for_refs(refs))
    }

    /// Return the selected-ref union minus the excluded-ref union.
    #[must_use]
    pub fn ordinals_for_ref_difference<'a, I, J>(&self, selected: I, excluded: J) -> Vec<u32>
    where
        I: IntoIterator<Item = &'a str>,
        J: IntoIterator<Item = &'a str>,
    {
        let mut selected = self.union_for_refs(selected);
        let excluded = self.union_for_refs(excluded);
        for (selected, excluded) in selected.iter_mut().zip(excluded) {
            *selected &= !excluded;
        }
        bitmap_positions(&selected)
    }

    /// Return a proven incremental closure for one exact prior ref tip.
    #[must_use]
    pub fn incremental_ordinals(
        &self,
        name: &str,
        to_ordinal: u32,
        haves: &[u32],
    ) -> Option<Vec<u32>> {
        if haves.contains(&to_ordinal) {
            return Some(Vec::new());
        }
        if let Some(transition) = self
            .transitions
            .get(name)
            .into_iter()
            .flat_map(|transitions| transitions.iter().rev())
            .find(|transition| {
                transition.to_ordinal == to_ordinal && haves.contains(&transition.from_ordinal)
            })
        {
            return Some(transition.objects.positions());
        }

        let history = self.incremental_history.get(name)?;
        let by_from = history
            .iter()
            .map(|transition| (transition.from_ordinal, transition))
            .collect::<HashMap<_, _>>();
        for have in haves {
            let mut current = *have;
            let mut selected = vec![0_u8; usize::try_from(self.object_count).ok()?.div_ceil(8)];
            let mut steps = 0usize;
            while current != to_ordinal {
                let Some(transition) = by_from.get(&current) else {
                    break;
                };
                transition.objects.union_into(&mut selected);
                current = transition.to_ordinal;
                steps = steps.saturating_add(1);
                if steps > history.len() {
                    break;
                }
            }
            if current == to_ordinal {
                return Some(bitmap_positions(&selected));
            }
        }
        None
    }

    /// Count distinct objects rooted at the supplied visible refs.
    #[must_use]
    pub fn object_count_for_refs<'a, I>(&self, refs: I) -> usize
    where
        I: IntoIterator<Item = &'a str>,
    {
        self.union_for_refs(refs)
            .iter()
            .map(|byte| byte.count_ones() as usize)
            .sum()
    }

    /// Return an authorization digest for the ordinal selection.
    ///
    /// The immutable catalog digest binds ordinals to their OIDs. Hashing the
    /// selected ordinals avoids materializing the full dictionary while still
    /// keeping response-pack cache keys generation- and authorization-bound.
    #[must_use]
    pub fn authorization_digest_for_refs<'a, I>(&self, refs: I) -> [u8; 32]
    where
        I: IntoIterator<Item = &'a str>,
    {
        let mut hash = blake3::Hasher::new();
        hash.update(b"crab.git-visibility.authorization.ordinal.v1\0");
        hash.update(self.git_validation_digest.as_bytes());
        hash.update(self.catalog_digest.as_bytes());
        for ordinal in self.ordinals_for_refs(refs) {
            hash.update(&ordinal.to_be_bytes());
        }
        *hash.finalize().as_bytes()
    }

    /// Return total ref memberships without materializing object IDs.
    ///
    /// A shared object is counted once for every ref that contains it. This
    /// metric can exceed [`MAX_GIT_VISIBILITY_OBJECTS`]; the proof limit applies
    /// to the unique object dictionary and the serialized proof size.
    #[must_use]
    pub fn membership_count(&self) -> u64 {
        self.refs.values().map(GitVisibilityClosure::len).sum()
    }

    fn union_for_refs<'a, I>(&self, refs: I) -> Vec<u8>
    where
        I: IntoIterator<Item = &'a str>,
    {
        let mut union = vec![0u8; usize::try_from(self.object_count).unwrap_or(0).div_ceil(8)];
        for closure in refs.into_iter().filter_map(|name| self.refs.get(name)) {
            closure.union_into(&mut union);
        }
        union
    }

    #[cfg(feature = "remote-index")]
    fn resize_bitmaps(&mut self) -> Result<()> {
        let object_count = usize::try_from(self.object_count)
            .map_err(|_| corrupt("Git object catalog count cannot be represented"))?;
        let bitmap_len = object_count.div_ceil(8);
        for closure in self.refs.values_mut() {
            closure.resize_bitmap(bitmap_len);
        }
        for transitions in self.transitions.values_mut() {
            for transition in transitions {
                transition.objects.resize_bitmap(bitmap_len);
            }
        }
        for transitions in self.incremental_history.values_mut() {
            for transition in transitions {
                transition.objects.resize_bitmap(bitmap_len);
            }
        }
        Ok(())
    }

    #[cfg(feature = "remote-index")]
    fn rebind_identity(
        &mut self,
        generation: u64,
        pack_index_hash: &str,
        git_validation_digest: &str,
        catalog_digest: &str,
        object_count: u64,
    ) -> Result<()> {
        if object_count < self.object_count {
            return Err(corrupt(
                "catalog-bound visibility update removed catalog ordinals",
            ));
        }
        self.generation = generation;
        self.pack_index_hash = pack_index_hash.to_owned();
        self.git_validation_digest = git_validation_digest.to_owned();
        self.catalog_digest = catalog_digest.to_owned();
        self.object_count = object_count;
        self.resize_bitmaps()?;
        self.validate()
    }

    #[cfg(feature = "remote-index")]
    fn remove_ref(&mut self, name: &str) {
        self.refs.remove(name);
        self.transitions.remove(name);
        self.incremental_history.remove(name);
    }

    #[cfg(feature = "remote-index")]
    fn apply_ordinal_edit(
        &mut self,
        name: String,
        edit: &GitVisibilityEdit,
        from_ordinal: Option<u32>,
        to_ordinal: u32,
        base_ref: Option<&str>,
        mut added: Vec<u32>,
        mut removed: Vec<u32>,
    ) -> Result<()> {
        edit.validate()?;
        let object_count = usize::try_from(self.object_count)
            .map_err(|_| corrupt("Git object catalog count cannot be represented"))?;
        if u64::from(to_ordinal) >= self.object_count {
            return Err(corrupt(
                "visibility edit target is outside its Git object catalog",
            ));
        }
        added.sort_unstable();
        added.dedup();
        removed.sort_unstable();
        removed.dedup();
        if added
            .iter()
            .chain(&removed)
            .any(|ordinal| usize::try_from(*ordinal).ok() >= Some(object_count))
        {
            return Err(corrupt(
                "visibility edit object is outside its Git object catalog",
            ));
        }

        let prior = match base_ref {
            Some(base_ref) => self
                .refs
                .get(base_ref)
                .map(GitVisibilityClosure::positions)
                .ok_or_else(|| corrupt("visibility base ref is absent from its prior proof"))?,
            None => self
                .refs
                .get(&name)
                .map(GitVisibilityClosure::positions)
                .unwrap_or_default(),
        };
        if edit.old_oid.is_none() && self.refs.contains_key(&name) {
            return Err(corrupt(
                "visibility add targets a ref already present in its prior catalog",
            ));
        }
        if let Some(from_ordinal) = from_ordinal
            && prior.binary_search(&from_ordinal).is_err()
        {
            return Err(corrupt(
                "visibility delta prior closure does not contain its old ref tip",
            ));
        }
        if edit.old_oid.is_some() && from_ordinal.is_none() {
            return Err(corrupt(
                "visibility delta old ref tip is absent from its prior catalog",
            ));
        }
        let positions = if edit.replaces {
            added.clone()
        } else {
            let mut positions = prior;
            for ordinal in &removed {
                let position = positions.binary_search(ordinal).map_err(|_| {
                    corrupt("visibility edit removes an object outside the prior closure")
                })?;
                positions.remove(position);
            }
            positions.extend(added.iter().copied());
            positions.sort_unstable();
            positions.dedup();
            positions
        };
        if positions.binary_search(&to_ordinal).is_err() {
            return Err(corrupt(
                "visibility edit result does not contain its new ref tip",
            ));
        }
        self.refs.insert(
            name.clone(),
            GitVisibilityClosure::from_positions(positions, object_count)?,
        );
        if edit.replaces || !removed.is_empty() {
            self.transitions.remove(&name);
            self.incremental_history.remove(&name);
            return Ok(());
        }
        let Some(from_ordinal) = from_ordinal else {
            self.transitions.remove(&name);
            self.incremental_history.remove(&name);
            return Ok(());
        };
        let transitions = self.transitions.entry(name.clone()).or_default();
        for transition in transitions.iter_mut() {
            let mut positions = transition.objects.positions();
            positions.extend(added.iter().copied());
            positions.sort_unstable();
            positions.dedup();
            transition.to_ordinal = to_ordinal;
            transition.objects = GitVisibilityClosure::from_positions(positions, object_count)?;
        }
        transitions.retain(|transition| transition.from_ordinal != from_ordinal);
        transitions.push(GitCatalogVisibilityTransition {
            from_ordinal,
            to_ordinal,
            objects: GitVisibilityClosure::from_positions(added.clone(), object_count)?,
        });
        if transitions.len() > MAX_VISIBILITY_TRANSITIONS_PER_REF {
            transitions.remove(0);
        }
        let history = self.incremental_history.entry(name).or_default();
        history.push(GitCatalogVisibilityTransition {
            from_ordinal,
            to_ordinal,
            objects: GitVisibilityClosure::from_positions(added, object_count)?,
        });
        if history.len() > MAX_VISIBILITY_HISTORY_TRANSITIONS_PER_REF {
            history.remove(0);
        }
        Ok(())
    }
}

fn validate_catalog_transitions(
    refs: &BTreeMap<String, GitVisibilityClosure>,
    transitions: &BTreeMap<String, Vec<GitCatalogVisibilityTransition>>,
    object_count: usize,
    maximum: usize,
    field: &str,
) -> Result<()> {
    for (name, transitions) in transitions {
        if !refs.contains_key(name) || transitions.len() > maximum {
            return Err(corrupt(format!("{field} do not match their ref")));
        }
        let reference = refs
            .get(name)
            .ok_or_else(|| corrupt(format!("{field} ref closure is absent")))?;
        for transition in transitions {
            if usize::try_from(transition.from_ordinal).ok() >= Some(object_count)
                || usize::try_from(transition.to_ordinal).ok() >= Some(object_count)
                || !reference.contains(transition.from_ordinal)
                || !reference.contains(transition.to_ordinal)
                || transition.objects.validate(object_count)? > MAX_GIT_VISIBILITY_OBJECTS
                || transition
                    .objects
                    .positions()
                    .into_iter()
                    .any(|position| !reference.contains(position))
            {
                return Err(corrupt(format!("{field} transition is invalid")));
            }
        }
    }
    Ok(())
}

impl GitVisibilityIndex {
    /// Return the retained SHA-1 dictionary in its current ordinal order.
    #[must_use]
    pub fn objects(&self) -> &[GitVisibilityOid] {
        &self.objects
    }

    /// Build a normalized proof from ref-rooted object sets.
    pub fn new(
        generation: u64,
        pack_index_hash: impl Into<String>,
        git_validation_digest: impl Into<String>,
        refs: BTreeMap<String, Vec<String>>,
    ) -> Result<Self> {
        if refs.len() > MAX_GIT_VISIBILITY_REFS {
            return Err(corrupt("visibility index contains too many refs"));
        }
        let mut decoded_refs = BTreeMap::new();
        let mut dictionary = BTreeSet::new();
        for (name, objects) in refs {
            validate_ref_name(&name)?;
            let mut decoded = objects
                .into_iter()
                .map(|oid| decode_oid(&oid))
                .collect::<Result<Vec<_>>>()?;
            decoded.sort_unstable();
            decoded.dedup();
            dictionary.extend(decoded.iter().copied());
            if dictionary.len() as u64 > MAX_GIT_VISIBILITY_OBJECTS {
                return Err(corrupt(
                    "visibility object dictionary contains too many objects",
                ));
            }
            decoded_refs.insert(name, decoded);
        }
        let objects = dictionary.into_iter().collect::<Vec<_>>();
        let positions = build_positions(&objects)?;
        let refs = decoded_refs
            .into_iter()
            .map(|(name, objects)| {
                let closure = objects
                    .into_iter()
                    .map(|oid| {
                        positions.get(&oid).copied().ok_or_else(|| {
                            corrupt("visibility closure object is absent from its dictionary")
                        })
                    })
                    .collect::<Result<Vec<_>>>()?;
                Ok((
                    name,
                    GitVisibilityClosure::from_positions(closure, positions.len())?,
                ))
            })
            .collect::<Result<_>>()?;
        let index = Self {
            version: GIT_VISIBILITY_INDEX_VERSION,
            generation,
            pack_index_hash: pack_index_hash.into(),
            git_validation_digest: git_validation_digest.into(),
            objects,
            positions,
            refs,
            transitions: BTreeMap::new(),
            incremental_history: BTreeMap::new(),
            bases: BTreeMap::new(),
        };
        index.validate()?;
        Ok(index)
    }

    #[cfg(any(feature = "storage", test))]
    fn from_parts(
        version: u32,
        generation: u64,
        pack_index_hash: String,
        git_validation_digest: String,
        objects: Vec<GitVisibilityOid>,
        refs: BTreeMap<String, GitVisibilityClosure>,
        transitions: BTreeMap<String, Vec<GitVisibilityTransition>>,
    ) -> Result<Self> {
        let positions = build_positions(&objects)?;
        let index = Self {
            version,
            generation,
            pack_index_hash,
            git_validation_digest,
            objects,
            positions,
            refs,
            transitions,
            incremental_history: BTreeMap::new(),
            bases: BTreeMap::new(),
        };
        index.validate()?;
        Ok(index)
    }

    /// Validate the object before it is used for authorization.
    pub fn validate(&self) -> Result<()> {
        if self.version != GIT_VISIBILITY_INDEX_VERSION {
            return Err(corrupt("visibility index version is unsupported"));
        }
        if !(self.pack_index_hash.is_empty() && self.refs.is_empty()) {
            validate_hash(&self.pack_index_hash, "pack index hash")?;
        }
        validate_hash(&self.git_validation_digest, "Git validation digest")?;
        self.validate_memberships()
    }

    fn validate_memberships(&self) -> Result<()> {
        if self.objects.len() as u64 > MAX_GIT_VISIBILITY_OBJECTS {
            return Err(corrupt(
                "visibility object dictionary contains too many objects",
            ));
        }
        if self.positions.len() != self.objects.len()
            || self.objects.iter().enumerate().any(|(position, oid)| {
                self.positions
                    .get(oid)
                    .and_then(|position| usize::try_from(*position).ok())
                    != Some(position)
            })
        {
            return Err(corrupt(
                "visibility object lookup does not match its dictionary",
            ));
        }
        if self.refs.len() > MAX_GIT_VISIBILITY_REFS {
            return Err(corrupt("visibility index contains too many refs"));
        }
        for (name, closure) in &self.refs {
            validate_ref_name(name)?;
            closure.validate(self.objects.len())?;
        }
        for (name, transitions) in &self.transitions {
            if !self.refs.contains_key(name)
                || transitions.len() > MAX_VISIBILITY_TRANSITIONS_PER_REF
            {
                return Err(corrupt("visibility transitions do not match their ref"));
            }
            for transition in transitions {
                let ref_closure = self
                    .refs
                    .get(name)
                    .ok_or_else(|| corrupt("visibility transition ref closure is absent"))?;
                if !self.contains_in_ref(name, &transition.from_oid)
                    || !self.contains_in_ref(name, &transition.to_oid)
                    || transition.objects.validate(self.objects.len())? > MAX_GIT_VISIBILITY_OBJECTS
                    || transition
                        .objects
                        .positions()
                        .into_iter()
                        .any(|position| !ref_closure.contains(position))
                {
                    return Err(corrupt("visibility transition is invalid"));
                }
            }
        }
        for (name, transitions) in &self.incremental_history {
            if !self.refs.contains_key(name)
                || transitions.len() > MAX_VISIBILITY_HISTORY_TRANSITIONS_PER_REF
            {
                return Err(corrupt(
                    "incremental visibility history does not match its ref",
                ));
            }
            let ref_closure = self
                .refs
                .get(name)
                .ok_or_else(|| corrupt("incremental visibility history ref closure is absent"))?;
            for transition in transitions {
                if !self.contains_in_ref(name, &transition.from_oid)
                    || !self.contains_in_ref(name, &transition.to_oid)
                    || transition.objects.validate(self.objects.len())? > MAX_GIT_VISIBILITY_OBJECTS
                    || transition
                        .objects
                        .positions()
                        .into_iter()
                        .any(|position| !ref_closure.contains(position))
                {
                    return Err(corrupt("incremental visibility history is invalid"));
                }
            }
        }
        Ok(())
    }

    #[cfg(feature = "storage")]
    fn validate_identity(
        &self,
        generation: u64,
        pack_index_hash: &str,
        git_validation_digest: &str,
    ) -> Result<()> {
        if self.generation != generation
            || self.pack_index_hash != pack_index_hash
            || self.git_validation_digest != git_validation_digest
        {
            return Err(corrupt(
                "visibility index does not match its immutable identity",
            ));
        }
        Ok(())
    }

    /// Return whether this proof covers the complete Git state of a manifest.
    #[must_use]
    pub fn matches_manifest(&self, manifest: &Manifest) -> bool {
        self.generation == manifest.generation
            && self.pack_index_hash == manifest.pack_index_hash
            && self.git_validation_digest == manifest.git_validation_digest
            && self.refs.keys().eq(manifest.refs.keys())
            && manifest.refs.iter().all(|(name, tip)| {
                decode_oid(tip)
                    .ok()
                    .is_some_and(|oid| self.contains_in_ref(name, &oid))
            })
            && manifest.peeled_refs.iter().all(|(name, peeled)| {
                decode_oid(peeled)
                    .ok()
                    .is_some_and(|oid| self.contains_in_ref(name, &oid))
            })
    }

    /// Return the number of refs in this proof.
    #[must_use]
    pub fn ref_count(&self) -> usize {
        self.refs.len()
    }

    /// Return whether this proof contains the named ref.
    #[must_use]
    pub fn contains_ref(&self, name: &str) -> bool {
        self.refs.contains_key(name)
    }

    /// Count the objects in one ref closure, or return `None` if the ref is absent.
    #[cfg(feature = "storage")]
    pub(crate) fn object_count(&self, name: &str) -> Option<u64> {
        self.refs.get(name).map(GitVisibilityClosure::len)
    }

    /// Return whether one ref closure contains an object.
    #[must_use]
    pub fn contains_in_ref(&self, name: &str, oid: &GitVisibilityOid) -> bool {
        self.positions.get(oid).is_some_and(|position| {
            self.refs
                .get(name)
                .is_some_and(|closure| closure.contains(*position))
        })
    }

    /// Whether the dictionary holds an object, which a current closure need not.
    #[cfg(feature = "storage")]
    pub(crate) fn retains(&self, oid: &GitVisibilityOid) -> bool {
        self.positions.contains_key(oid)
    }

    /// Return whether one ref closure contains a canonical hexadecimal object ID.
    #[must_use]
    pub fn contains_hex_in_ref(&self, name: &str, oid: &str) -> bool {
        decode_oid(oid)
            .ok()
            .is_some_and(|oid| self.contains_in_ref(name, &oid))
    }

    /// Return whether any ref closure contains a canonical hexadecimal object ID.
    #[must_use]
    pub fn contains_hex_in_any_ref(&self, oid: &str) -> bool {
        decode_oid(oid).ok().is_some_and(|oid| {
            self.positions.get(&oid).is_some_and(|position| {
                self.refs
                    .values()
                    .any(|closure| closure.contains(*position))
            })
        })
    }

    /// Return one ref closure as canonical hexadecimal IDs.
    #[must_use]
    pub fn objects_for_ref(&self, name: &str) -> Option<Vec<String>> {
        self.refs.get(name).map(|closure| {
            let mut objects = closure
                .positions()
                .into_iter()
                .filter_map(|position| usize::try_from(position).ok())
                .filter_map(|position| self.objects.get(position))
                .map(encode_oid)
                .collect::<Vec<_>>();
            // Catalog ordinals follow physical pack publication order. Keep the
            // public closure contract sorted so set operations remain correct.
            objects.sort_unstable();
            objects
        })
    }

    /// Materialize all ref closures for rebuild boundaries.
    #[must_use]
    pub fn ref_closures(&self) -> BTreeMap<String, Vec<String>> {
        self.refs
            .keys()
            .filter_map(|name| {
                self.objects_for_ref(name)
                    .map(|objects| (name.clone(), objects))
            })
            .collect()
    }

    /// Return the union of objects rooted at the supplied visible refs.
    #[must_use]
    pub fn objects_for_refs<'a, I>(&self, refs: I) -> Vec<GitVisibilityOid>
    where
        I: IntoIterator<Item = &'a str>,
    {
        let union = self.union_for_refs(refs);
        bitmap_positions(&union)
            .into_iter()
            .filter_map(|position| usize::try_from(position).ok())
            .filter_map(|position| self.objects.get(position).copied())
            .collect()
    }

    /// Return the selected-ref union minus the excluded-ref union.
    #[must_use]
    pub fn objects_for_ref_difference<'a, I, J>(
        &self,
        selected: I,
        excluded: J,
    ) -> Vec<GitVisibilityOid>
    where
        I: IntoIterator<Item = &'a str>,
        J: IntoIterator<Item = &'a str>,
    {
        let mut selected = self.union_for_refs(selected);
        let excluded = self.union_for_refs(excluded);
        for (selected, excluded) in selected.iter_mut().zip(excluded) {
            *selected &= !excluded;
        }
        bitmap_positions(&selected)
            .into_iter()
            .filter_map(|position| usize::try_from(position).ok())
            .filter_map(|position| self.objects.get(position).copied())
            .collect()
    }

    /// Return a proven incremental closure for one exact prior ref tip.
    #[must_use]
    pub fn incremental_objects(
        &self,
        name: &str,
        to_oid: &GitVisibilityOid,
        haves: &[GitVisibilityOid],
    ) -> Option<Vec<GitVisibilityOid>> {
        if haves.contains(to_oid) {
            return Some(Vec::new());
        }
        if let Some(transition) = self
            .transitions
            .get(name)
            .into_iter()
            .flat_map(|transitions| transitions.iter().rev())
            .find(|transition| transition.to_oid == *to_oid && haves.contains(&transition.from_oid))
        {
            return Some(
                transition
                    .objects
                    .positions()
                    .into_iter()
                    .filter_map(|position| usize::try_from(position).ok())
                    .filter_map(|position| self.objects.get(position).copied())
                    .collect(),
            );
        }

        let history = self.incremental_history.get(name)?;
        let by_from = history
            .iter()
            .map(|transition| (transition.from_oid, transition))
            .collect::<HashMap<_, _>>();
        for have in haves {
            let mut current = *have;
            let mut selected = vec![0_u8; self.objects.len().div_ceil(8)];
            let mut steps = 0usize;
            while current != *to_oid {
                let Some(transition) = by_from.get(&current) else {
                    break;
                };
                transition.objects.union_into(&mut selected);
                current = transition.to_oid;
                steps = steps.saturating_add(1);
                if steps > history.len() {
                    break;
                }
            }
            if current == *to_oid {
                return Some(
                    bitmap_positions(&selected)
                        .into_iter()
                        .filter_map(|position| usize::try_from(position).ok())
                        .filter_map(|position| self.objects.get(position).copied())
                        .collect(),
                );
            }
        }
        None
    }

    /// Count the distinct objects rooted at the supplied visible refs.
    #[must_use]
    pub fn object_count_for_refs<'a, I>(&self, refs: I) -> usize
    where
        I: IntoIterator<Item = &'a str>,
    {
        self.union_for_refs(refs)
            .iter()
            .map(|byte| byte.count_ones() as usize)
            .sum()
    }

    /// Return a stable digest of the object authorization union for selected refs.
    ///
    /// Ref names are deliberately excluded so reusable artifacts reveal only
    /// the immutable object authorization set, not mutable repository labels.
    #[must_use]
    pub fn authorization_digest_for_refs<'a, I>(&self, refs: I) -> [u8; 32]
    where
        I: IntoIterator<Item = &'a str>,
    {
        let union = self.union_for_refs(refs);
        let mut hash = blake3::Hasher::new();
        hash.update(b"crab.git-visibility.authorization.v1\0");
        hash.update(self.git_validation_digest.as_bytes());
        for position in bitmap_positions(&union) {
            if let Ok(position) = usize::try_from(position)
                && let Some(oid) = self.objects.get(position)
            {
                hash.update(oid);
            }
        }
        *hash.finalize().as_bytes()
    }

    /// Return whether an object is proven reachable from one of the supplied refs.
    #[must_use]
    pub fn contains_for_refs<'a, I>(&self, refs: I, oid: &GitVisibilityOid) -> bool
    where
        I: IntoIterator<Item = &'a str>,
    {
        self.positions.get(oid).is_some_and(|position| {
            refs.into_iter().any(|name| {
                self.refs
                    .get(name)
                    .is_some_and(|closure| closure.contains(*position))
            })
        })
    }

    /// Return total ref memberships without materializing object IDs.
    #[must_use]
    pub fn membership_count(&self) -> u64 {
        self.refs.values().map(GitVisibilityClosure::len).sum()
    }

    pub fn checkpoint_history(&self) -> BTreeMap<String, Vec<GitVisibilityCheckpointTransition>> {
        self.incremental_history
            .iter()
            .map(|(name, transitions)| {
                let transitions = transitions
                    .iter()
                    .map(|transition| self.checkpoint_transition(transition))
                    .collect();
                (name.clone(), transitions)
            })
            .collect()
    }

    fn checkpoint_transition(
        &self,
        transition: &GitVisibilityTransition,
    ) -> GitVisibilityCheckpointTransition {
        let mut objects = transition
            .objects
            .positions()
            .into_iter()
            .filter_map(|position| usize::try_from(position).ok())
            .filter_map(|position| self.objects.get(position))
            .map(encode_oid)
            .collect::<Vec<_>>();
        objects.sort_unstable();
        GitVisibilityCheckpointTransition {
            from_oid: encode_oid(&transition.from_oid),
            to_oid: encode_oid(&transition.to_oid),
            objects,
        }
    }

    /// Return the bounded recent transition history used by warm fetches.
    ///
    /// Checkpoints retain the complete history in their body, but control-only
    /// readers need only a recent suffix to avoid a visibility walk. Missing
    /// older links deliberately make the reader fall back to the authenticated
    /// catalog/traversal path.
    pub fn recent_checkpoint_history(
        &self,
    ) -> BTreeMap<String, Vec<GitVisibilityCheckpointTransition>> {
        self.incremental_history
            .iter()
            .map(|(name, transitions)| {
                let start = transitions
                    .len()
                    .saturating_sub(MAX_CHECKPOINT_FOOTER_TRANSITIONS_PER_REF);
                (
                    name.clone(),
                    transitions[start..]
                        .iter()
                        .map(|transition| self.checkpoint_transition(transition))
                        .collect(),
                )
            })
            .collect()
    }

    /// Validate transition records before they are used as a control-only hint.
    pub fn validate_checkpoint_history(
        history: &BTreeMap<String, Vec<GitVisibilityCheckpointTransition>>,
    ) -> Result<()> {
        for (name, transitions) in history {
            if !name.starts_with("refs/") {
                return Err(corrupt("checkpoint history contains an invalid ref name"));
            }
            if transitions.len() > MAX_CHECKPOINT_FOOTER_TRANSITIONS_PER_REF {
                return Err(corrupt(
                    "checkpoint history exceeds its footer transition bound",
                ));
            }
            for transition in transitions {
                validate_oid(&transition.from_oid)?;
                validate_oid(&transition.to_oid)?;
                validate_sorted_oids(&transition.objects, "checkpoint history")?;
            }
        }
        Ok(())
    }

    /// Return the dense dictionary and ordinal closures used by a compact
    /// capsule checkpoint proof.
    pub(crate) fn ordinal_parts(&self) -> Result<GitVisibilityOrdinalParts> {
        self.validate()?;
        // Ref updates append unseen objects to preserve existing ordinals; the wire
        // snapshot still needs canonical OID order, so remap every ordinal here.
        let (objects, remap) = canonical_ordinal_dictionary(&self.objects)?;
        let canonical = remap
            .iter()
            .enumerate()
            .all(|(index, ordinal)| index == *ordinal as usize);
        // All refs use the same ordinal permutation. Retain only long ordered
        // runs once, so dense shared history can move by words instead of
        // visiting every membership again for every ref.
        let bitmap_remap = if canonical {
            None
        } else {
            Some(BitmapRemap::new(&remap)?)
        };
        let refs = self
            .refs
            .iter()
            .map(|(name, closure)| {
                let closure = match &bitmap_remap {
                    Some(remap) => closure.remap(remap)?,
                    None => closure.clone(),
                };
                Ok((name.clone(), closure))
            })
            .collect::<Result<_>>()?;
        let transitions = remap_ordinal_transitions(
            ordinal_transitions(&self.transitions, &self.positions)?,
            &remap,
        )?;
        let incremental_history = remap_ordinal_transitions(
            ordinal_transitions(&self.incremental_history, &self.positions)?,
            &remap,
        )?;
        Ok(GitVisibilityOrdinalParts {
            objects,
            remap,
            refs,
            transitions,
            incremental_history,
        })
    }

    /// Restore a validated visibility index from an ordinal proof.
    pub(crate) fn from_ordinal_parts(
        generation: u64,
        pack_index_hash: impl Into<String>,
        git_validation_digest: impl Into<String>,
        objects: Vec<GitVisibilityOid>,
        refs: BTreeMap<String, GitVisibilityClosure>,
        transitions: BTreeMap<String, Vec<GitVisibilityOrdinalTransition>>,
        incremental_history: BTreeMap<String, Vec<GitVisibilityOrdinalTransition>>,
    ) -> Result<Self> {
        let positions = build_positions(&objects)?;
        let object_count = objects.len();
        let transitions = restore_ordinal_transitions(transitions, &objects, object_count)?;
        let incremental_history =
            restore_ordinal_transitions(incremental_history, &objects, object_count)?;
        let index = Self {
            version: GIT_VISIBILITY_INDEX_VERSION,
            generation,
            pack_index_hash: pack_index_hash.into(),
            git_validation_digest: git_validation_digest.into(),
            objects,
            positions,
            refs,
            transitions,
            incremental_history,
            bases: BTreeMap::new(),
        };
        index.validate()?;
        Ok(index)
    }

    /// Remove one ref and every transition whose authority depends on it.
    pub fn remove_ref(&mut self, name: &str) {
        self.refs.remove(name);
        self.transitions.remove(name);
        self.incremental_history.remove(name);
    }

    /// Forget the recorded steps between ref tips. Every closure stays complete.
    pub fn forget_history(&mut self) {
        self.transitions.clear();
        self.incremental_history.clear();
    }

    /// Record how a ref grew before its first recorded step. `tip` is where it points.
    ///
    /// `steps` run from the oldest to the newest, and the newest has to end where the
    /// recorded ones start. Returns whether they fit. If not, nothing changes. The
    /// caller vouches that each step lists all that it added.
    pub fn record_earlier_steps(
        &mut self,
        name: &str,
        tip: &GitVisibilityOid,
        steps: &[GitVisibilityStep],
    ) -> bool {
        let earlier = self.earlier_transitions(name, tip, steps);
        let fits = earlier.is_some();
        if let Some(earlier) = earlier {
            let history = self.incremental_history.entry(name.to_owned());
            history.or_default().splice(..0, earlier);
        }
        fits
    }

    fn earlier_transitions(
        &self,
        name: &str,
        tip: &GitVisibilityOid,
        steps: &[GitVisibilityStep],
    ) -> Option<Vec<GitVisibilityTransition>> {
        let closure = self.refs.get(name)?;
        let position = |oid| {
            let position = self.positions.get(oid).copied();
            position.filter(|position| closure.contains(*position))
        };
        let recorded = self.incremental_history.get(name);
        let recorded = recorded.map_or(&[][..], Vec::as_slice);
        if steps.is_empty()
            || recorded.len() + steps.len() > MAX_VISIBILITY_HISTORY_TRANSITIONS_PER_REF
        {
            return None;
        }
        let mut next = recorded.first().map_or(tip, |step| &step.from_oid);
        let mut earlier = Vec::with_capacity(steps.len());
        for step in steps.iter().rev() {
            if step.to != *next {
                return None;
            }
            position(&step.from)?;
            position(&step.to)?;
            let added = step.added.iter().map(position);
            let mut added = added.collect::<Option<Vec<_>>>()?;
            // The dictionary appends what later pushes brought.
            added.sort_unstable();
            added.dedup();
            earlier.push(GitVisibilityTransition {
                from_oid: step.from,
                to_oid: step.to,
                objects: GitVisibilityClosure::from_positions(added, self.objects.len()).ok()?,
            });
            next = &step.from;
        }
        earlier.reverse();
        Some(earlier)
    }

    /// Keep the closures of `tips` for evidence that borrows them, also after
    /// their refs move on. `refs` names the tips that this proof describes.
    ///
    /// Call [`Self::drop_bases`] once the borrowing evidence is applied.
    pub fn keep_bases(
        &mut self,
        tips: BTreeSet<GitVisibilityOid>,
        refs: &BTreeMap<String, String>,
    ) -> Result<()> {
        self.bases = tips.into_iter().map(|tip| (tip, None)).collect();
        if !self.bases.is_empty() {
            for (name, tip) in refs {
                self.keep_base(&decode_oid(tip)?, name);
            }
        }
        Ok(())
    }

    /// Release the closures of [`Self::keep_bases`].
    pub fn drop_bases(&mut self) {
        self.bases.clear();
    }

    /// Whether evidence can borrow the closure of exactly this tip.
    pub(crate) fn has_base(&self, tip: &GitVisibilityOid) -> bool {
        self.bases.get(tip).is_some_and(Option::is_some)
    }

    fn keep_base(&mut self, tip: &GitVisibilityOid, name: &str) {
        if let Some(base) = self.bases.get_mut(tip)
            && base.is_none()
        {
            *base = self.refs.get(name).cloned();
        }
    }

    /// Admit an initial shared transaction without expanding repeated memberships.
    /// Returns false when existing state or dictionary coverage needs ordinary edits.
    pub fn apply_initial_shared_ref_edits(
        &mut self,
        edits: &BTreeMap<String, GitVisibilityEdit>,
    ) -> Result<bool> {
        if edits.len() > MAX_GIT_VISIBILITY_REFS {
            return Err(corrupt("visibility index contains too many refs"));
        }
        if !self.objects.is_empty()
            || !self.refs.is_empty()
            || !self.transitions.is_empty()
            || !self.incremental_history.is_empty()
            || edits.is_empty()
        {
            return Ok(false);
        }
        let Some(dictionary) = edits
            .values()
            .find_map(|edit| edit.added.shared_dictionary())
        else {
            return Ok(false);
        };
        if edits.values().any(|edit| {
            edit.old_oid.is_some()
                || !edit.removed.is_empty()
                || !edit
                    .added
                    .shared_dictionary()
                    .is_some_and(|other| std::sync::Arc::ptr_eq(dictionary, other))
        }) {
            return Ok(false);
        }
        self.validate()?;
        for (name, edit) in edits {
            validate_ref_name(name)?;
            edit.validate()?;
        }
        // A retained dictionary entry is not evidence of an addition. Require
        // exact union coverage before installing its ordinals into this index.
        if GitVisibilityObjects::union(edits.values().map(|edit| &edit.added))?.len()
            != dictionary.objects().len()
        {
            return Ok(false);
        }
        let objects = dictionary
            .objects()
            .iter()
            .map(|oid| decode_oid(oid))
            .collect::<Result<Vec<_>>>()?;
        let positions = build_positions(&objects)?;
        let mut refs = BTreeMap::new();
        for (name, edit) in edits {
            let closure = if let Some((_, chunks)) = edit.added.shared_parts() {
                let mut bitmap = Vec::with_capacity(objects.len().div_ceil(8));
                bitmap.extend(
                    chunks
                        .iter()
                        .flat_map(|chunk| chunk.iter().copied())
                        .take(objects.len().div_ceil(8)),
                );
                GitVisibilityClosure::Bitmap(Arc::new(bitmap))
            } else {
                GitVisibilityClosure::from_positions(
                    edit.added
                        .iter()
                        .map(|oid| {
                            positions
                                .get(&decode_oid(oid)?)
                                .copied()
                                .ok_or_else(|| corrupt("shared addition escapes its dictionary"))
                        })
                        .collect::<Result<_>>()?,
                    objects.len(),
                )?
            };
            if !positions
                .get(&decode_oid(&edit.new_oid)?)
                .is_some_and(|position| closure.contains(*position))
            {
                return Err(corrupt(
                    "visibility edit result does not contain its new ref tip",
                ));
            }
            refs.insert(name.clone(), closure);
        }
        let index = Self {
            version: self.version,
            generation: self.generation,
            pack_index_hash: self.pack_index_hash.clone(),
            git_validation_digest: self.git_validation_digest.clone(),
            objects,
            positions,
            refs,
            transitions: BTreeMap::new(),
            incremental_history: BTreeMap::new(),
            bases: std::mem::take(&mut self.bases),
        };
        // Captures use an empty pack-index identity until the final manifest
        // is known. Preserve that state while validating every membership;
        // bind_identity still performs complete validation before authorization.
        index.validate_memberships()?;
        *self = index;
        for (name, edit) in edits {
            self.keep_base(&decode_oid(&edit.new_oid)?, name);
        }
        Ok(true)
    }

    /// Apply one authenticated edit over the ref's own closure while retaining
    /// incremental history.
    ///
    /// An error leaves this proof without the ref, so its caller has to drop it.
    pub fn apply_ref_edit(&mut self, name: String, edit: &GitVisibilityEdit) -> Result<()> {
        // A copy would cost as much as the whole closure for each edit.
        let own = self.refs.remove(&name);
        self.apply_edit(
            name,
            edit,
            own.unwrap_or(GitVisibilityClosure::Sparse(Vec::new())),
        )
    }

    /// Add the objects of these edits to the dictionary before the edits are applied.
    ///
    /// Each growth touches every closure and every recorded step. A reader that
    /// applies many edits lets the dictionary grow only once.
    pub fn admit_objects<'a>(
        &mut self,
        edits: impl IntoIterator<Item = &'a GitVisibilityEdit>,
    ) -> Result<()> {
        let mut objects = Vec::new();
        for edit in edits {
            for oid in &edit.added {
                objects.push(decode_oid(oid)?);
            }
        }
        self.admit(&objects)
    }

    fn admit(&mut self, objects: &[GitVisibilityOid]) -> Result<()> {
        let previous_count = self.objects.len();
        for oid in objects {
            if self.positions.contains_key(oid) {
                continue;
            }
            if self.objects.len() as u64 >= MAX_GIT_VISIBILITY_OBJECTS {
                return Err(corrupt("visibility object dictionary is too large"));
            }
            let position = u32::try_from(self.objects.len())
                .map_err(|_| corrupt("visibility object dictionary is too large"))?;
            self.objects.push(*oid);
            self.positions.insert(*oid, position);
        }
        if self.objects.len() != previous_count {
            let bitmap_len = self.objects.len().div_ceil(8);
            for closure in self.refs.values_mut() {
                closure.resize_bitmap(bitmap_len);
            }
            let steps = self.transitions.values_mut();
            for step in steps.chain(self.incremental_history.values_mut()).flatten() {
                step.objects.resize_bitmap(bitmap_len);
            }
        }
        Ok(())
    }

    /// Apply one authenticated edit over the kept closure of the tip it names.
    pub(crate) fn apply_borrowed_ref_edit(
        &mut self,
        name: String,
        edit: &GitVisibilityEdit,
    ) -> Result<()> {
        let tip = edit.old_oid.as_deref().map(decode_oid).transpose()?;
        let base = tip
            .and_then(|tip| self.bases.get(&tip)?.clone())
            .ok_or_else(|| corrupt("visibility base tip is absent from its prior proof"))?;
        // The ref's own recorded steps do not lead to the borrowed tip.
        self.transitions.remove(&name);
        self.incremental_history.remove(&name);
        self.apply_edit(name, edit, base)
    }

    fn apply_edit(
        &mut self,
        name: String,
        edit: &GitVisibilityEdit,
        mut closure: GitVisibilityClosure,
    ) -> Result<()> {
        edit.validate()?;

        let old_position =
            edit.old_oid
                .as_deref()
                .map(decode_oid)
                .transpose()?
                .map(|oid| {
                    self.positions.get(&oid).copied().ok_or_else(|| {
                        corrupt("visibility edit old tip is absent from its dictionary")
                    })
                })
                .transpose()?;

        if let Some(old_position) = old_position
            && !closure.contains(old_position)
        {
            return Err(corrupt(
                "visibility delta prior closure does not contain its old ref tip",
            ));
        }

        let to_oid = decode_oid(&edit.new_oid)?;
        let decoded_added = edit
            .added
            .iter()
            .map(|encoded| decode_oid(encoded))
            .collect::<Result<Vec<_>>>()?;
        let removed = edit
            .removed
            .iter()
            .map(|encoded| {
                let oid = decode_oid(encoded)?;
                self.positions
                    .get(&oid)
                    .copied()
                    .ok_or_else(|| corrupt("visibility edit removes an unknown object"))
            })
            .collect::<Result<Vec<_>>>()?;
        if removed.iter().any(|position| !closure.contains(*position)) {
            return Err(corrupt(
                "visibility edit removes an object outside the prior closure",
            ));
        }
        if !self.positions.contains_key(&to_oid) && !decoded_added.contains(&to_oid) {
            return Err(corrupt(
                "visibility edit new tip is absent from its dictionary and additions",
            ));
        }
        self.admit(&decoded_added)?;
        let mut added = decoded_added
            .iter()
            .filter_map(|oid| self.positions.get(oid).copied())
            .collect::<Vec<_>>();
        added.sort_unstable();
        added.dedup();

        if edit.replaces {
            closure = GitVisibilityClosure::Sparse(Vec::new());
        }
        closure.remove_positions(&removed)?;
        // A pack can repeat older objects, for example when a file reverts.
        // Only the closure of the exact old tip proves that a client with this
        // tip already has them. The shared dictionary cannot.
        if old_position.is_some() && !edit.replaces && removed.is_empty() {
            added.retain(|position| !closure.contains(*position));
        }
        closure.add_positions(&added, self.objects.len())?;
        // Ref edits start sparse, but a large import must not retain one u32
        // for every membership across thousands of overlapping histories.
        if let GitVisibilityClosure::Sparse(positions) = closure {
            closure = GitVisibilityClosure::from_positions(positions, self.objects.len())?;
        }
        let to_position = self
            .positions
            .get(&to_oid)
            .copied()
            .ok_or_else(|| corrupt("visibility edit new tip is absent from its dictionary"))?;
        if !closure.contains(to_position) {
            return Err(corrupt(
                "visibility edit result does not contain its new ref tip",
            ));
        }
        self.refs.insert(name.clone(), closure);
        self.keep_base(&to_oid, &name);
        let from_oid = edit.old_oid.as_deref().map(decode_oid).transpose()?;
        // A ref that starts at another ref's exact tip has no step of its own.
        let from_oid = from_oid.filter(|from| *from != to_oid);
        if edit.replaces || !edit.removed.is_empty() {
            self.transitions.remove(&name);
            self.incremental_history.remove(&name);
            return Ok(());
        }
        let Some(from_oid) = from_oid else {
            self.transitions.remove(&name);
            self.incremental_history.remove(&name);
            return Ok(());
        };
        let transitions = self.transitions.entry(name.clone()).or_default();
        for transition in transitions.iter_mut() {
            transition.to_oid = to_oid;
            transition
                .objects
                .add_positions(&added, self.objects.len())?;
        }
        transitions.retain(|transition| transition.from_oid != from_oid);
        transitions.push(GitVisibilityTransition {
            from_oid,
            to_oid,
            objects: GitVisibilityClosure::from_positions(added.clone(), self.objects.len())?,
        });
        if transitions.len() > MAX_VISIBILITY_TRANSITIONS_PER_REF {
            transitions.remove(0);
        }
        let history = self.incremental_history.entry(name).or_default();
        history.push(GitVisibilityTransition {
            from_oid,
            to_oid,
            objects: GitVisibilityClosure::from_positions(added, self.objects.len())?,
        });
        if history.len() > MAX_VISIBILITY_HISTORY_TRANSITIONS_PER_REF {
            history.remove(0);
        }
        Ok(())
    }

    /// Bind a materialized proof to its exact immutable repository identity.
    pub fn bind_identity(
        &mut self,
        generation: u64,
        pack_index_hash: &str,
        git_validation_digest: &str,
    ) -> Result<()> {
        self.version = GIT_VISIBILITY_INDEX_VERSION;
        self.generation = generation;
        self.pack_index_hash = pack_index_hash.to_owned();
        self.git_validation_digest = git_validation_digest.to_owned();
        self.validate()
    }

    fn union_for_refs<'a, I>(&self, refs: I) -> Vec<u8>
    where
        I: IntoIterator<Item = &'a str>,
    {
        let mut union = vec![0u8; self.objects.len().div_ceil(8)];
        for closure in refs.into_iter().filter_map(|name| self.refs.get(name)) {
            closure.union_into(&mut union);
        }
        union
    }
}

fn ordinal_transitions(
    source: &BTreeMap<String, Vec<GitVisibilityTransition>>,
    positions: &HashMap<GitVisibilityOid, u32>,
) -> Result<BTreeMap<String, Vec<GitVisibilityOrdinalTransition>>> {
    source
        .iter()
        .map(|(name, transitions)| {
            let transitions = transitions
                .iter()
                .map(|transition| {
                    let from_ordinal = positions
                        .get(&transition.from_oid)
                        .copied()
                        .ok_or_else(|| corrupt("visibility transition source is absent"))?;
                    let to_ordinal = positions
                        .get(&transition.to_oid)
                        .copied()
                        .ok_or_else(|| corrupt("visibility transition target is absent"))?;
                    Ok(GitVisibilityOrdinalTransition {
                        from_ordinal,
                        to_ordinal,
                        objects: transition.objects.positions(),
                    })
                })
                .collect::<Result<Vec<_>>>()?;
            Ok((name.clone(), transitions))
        })
        .collect()
}

fn canonical_ordinal_dictionary(
    objects: &[GitVisibilityOid],
) -> Result<(Vec<GitVisibilityOid>, Vec<u32>)> {
    if objects.windows(2).all(|window| window[0] < window[1]) {
        let remap = (0..objects.len())
            .map(|position| {
                u32::try_from(position)
                    .map_err(|_| corrupt("visibility object dictionary is too large"))
            })
            .collect::<Result<Vec<_>>>()?;
        return Ok((objects.to_vec(), remap));
    }
    let mut order = (0..objects.len()).collect::<Vec<_>>();
    order.sort_unstable_by_key(|position| objects[*position]);
    let mut remap = vec![0_u32; objects.len()];
    let mut canonical = Vec::with_capacity(objects.len());
    for (canonical_position, original_position) in order.into_iter().enumerate() {
        let canonical_position = u32::try_from(canonical_position)
            .map_err(|_| corrupt("visibility object dictionary is too large"))?;
        remap[original_position] = canonical_position;
        canonical.push(objects[original_position]);
    }
    Ok((canonical, remap))
}

fn remap_ordinal_positions(positions: Vec<u32>, remap: &[u32]) -> Result<Vec<u32>> {
    let mut remapped = positions
        .into_iter()
        .map(|position| {
            let position = usize::try_from(position)
                .map_err(|_| corrupt("visibility ordinal cannot be represented"))?;
            remap
                .get(position)
                .copied()
                .ok_or_else(|| corrupt("visibility ordinal is outside its dictionary"))
        })
        .collect::<Result<Vec<_>>>()?;
    remapped.sort_unstable();
    remapped.dedup();
    Ok(remapped)
}

fn remap_ordinal_transitions(
    source: BTreeMap<String, Vec<GitVisibilityOrdinalTransition>>,
    remap: &[u32],
) -> Result<BTreeMap<String, Vec<GitVisibilityOrdinalTransition>>> {
    source
        .into_iter()
        .map(|(name, transitions)| {
            let transitions = transitions
                .into_iter()
                .map(|mut transition| {
                    transition.from_ordinal = remap_ordinal(
                        transition.from_ordinal,
                        remap,
                        "visibility transition source ordinal",
                    )?;
                    transition.to_ordinal = remap_ordinal(
                        transition.to_ordinal,
                        remap,
                        "visibility transition target ordinal",
                    )?;
                    transition.objects = remap_ordinal_positions(transition.objects, remap)?;
                    Ok(transition)
                })
                .collect::<Result<Vec<_>>>()?;
            Ok((name, transitions))
        })
        .collect()
}

fn remap_ordinal(position: u32, remap: &[u32], field: &str) -> Result<u32> {
    let position =
        usize::try_from(position).map_err(|_| corrupt(format!("{field} cannot be represented")))?;
    remap
        .get(position)
        .copied()
        .ok_or_else(|| corrupt(format!("{field} is outside its dictionary")))
}

fn restore_ordinal_transitions(
    source: BTreeMap<String, Vec<GitVisibilityOrdinalTransition>>,
    objects: &[GitVisibilityOid],
    object_count: usize,
) -> Result<BTreeMap<String, Vec<GitVisibilityTransition>>> {
    source
        .into_iter()
        .map(|(name, transitions)| {
            let transitions = transitions
                .into_iter()
                .map(|transition| {
                    let from_oid = *objects
                        .get(usize::try_from(transition.from_ordinal).map_err(|_| {
                            corrupt("visibility transition source ordinal overflows")
                        })?)
                        .ok_or_else(|| corrupt("visibility transition source is out of range"))?;
                    let to_oid = *objects
                        .get(usize::try_from(transition.to_ordinal).map_err(|_| {
                            corrupt("visibility transition target ordinal overflows")
                        })?)
                        .ok_or_else(|| corrupt("visibility transition target is out of range"))?;
                    Ok(GitVisibilityTransition {
                        from_oid,
                        to_oid,
                        objects: GitVisibilityClosure::from_positions(
                            transition.objects,
                            object_count,
                        )?,
                    })
                })
                .collect::<Result<Vec<_>>>()?;
            Ok((name, transitions))
        })
        .collect()
}

fn build_positions(objects: &[GitVisibilityOid]) -> Result<HashMap<GitVisibilityOid, u32>> {
    let mut positions = HashMap::with_capacity(objects.len());
    for (position, oid) in objects.iter().copied().enumerate() {
        let position = u32::try_from(position)
            .map_err(|_| corrupt("visibility object dictionary is too large"))?;
        if positions.insert(oid, position).is_some() {
            return Err(corrupt("visibility object dictionary must be deduplicated"));
        }
    }
    Ok(positions)
}

fn bitmap_positions(bitmap: &[u8]) -> Vec<u32> {
    let mut positions = Vec::new();
    for (byte_index, byte) in bitmap.iter().enumerate() {
        for bit_index in 0..8 {
            if byte & (1 << bit_index) == 0 {
                continue;
            }
            if let Some(position) = byte_index
                .checked_mul(8)
                .and_then(|position| position.checked_add(bit_index))
                .and_then(|position| u32::try_from(position).ok())
            {
                positions.push(position);
            }
        }
    }
    positions
}

fn validate_ref_name(name: &str) -> Result<()> {
    if name.is_empty() || name.bytes().any(|byte| byte.is_ascii_control()) {
        return Err(corrupt("visibility index contains an invalid ref name"));
    }
    Ok(())
}

fn validate_oid(value: &str) -> Result<()> {
    if value.len() != 40
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return Err(corrupt("visibility index contains an invalid object ID"));
    }
    Ok(())
}

pub(crate) fn decode_oid(value: &str) -> Result<GitVisibilityOid> {
    validate_oid(value)?;
    let mut decoded = [0u8; 20];
    let (pairs, remainder) = value.as_bytes().as_chunks::<2>();
    if !remainder.is_empty() {
        return Err(corrupt("visibility object ID has an incomplete byte"));
    }
    for (output, pair) in decoded.iter_mut().zip(pairs) {
        *output = (hex_value(pair[0]) << 4) | hex_value(pair[1]);
    }
    Ok(decoded)
}

fn hex_value(value: u8) -> u8 {
    match value {
        b'0'..=b'9' => value - b'0',
        b'a'..=b'f' => value - b'a' + 10,
        _ => 0,
    }
}

pub(crate) fn encode_oid(oid: &GitVisibilityOid) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut encoded = String::with_capacity(40);
    for byte in oid {
        encoded.push(char::from(HEX[usize::from(byte >> 4)]));
        encoded.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    encoded
}

fn validate_hash(value: &str, field: &str) -> Result<()> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return Err(corrupt(format!("{field} is not lowercase hexadecimal")));
    }
    Ok(())
}

fn corrupt(reason: impl Into<String>) -> MetadataError {
    MetadataError::CorruptObject {
        path: "git-visibility-index".to_owned(),
        reason: reason.into(),
    }
}

#[cfg(feature = "storage")]
mod storage;

#[cfg(feature = "storage")]
pub use storage::{
    GitVisibilityFormat, GitVisibilityRead, compact_journal_edits, digest_bound_available,
    ensure_catalog_bound, prepare_catalog_journal_edits, read, read_edit, read_for_manifest,
    read_with_format, upload_digest_bound_if_absent, upload_edit, upload_if_absent,
};

#[cfg(all(feature = "remote-index", feature = "storage"))]
pub use storage::{
    GitCatalogVisibilityRead, catalog_bound_available, pending_bound_available,
    read_catalog_with_format,
};

#[cfg(test)]
mod tests;

#[cfg(test)]
#[path = "../../tests/fixtures/git_visibility_projection.rs"]
mod projection_tests;
