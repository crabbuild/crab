use std::collections::BTreeMap;
#[cfg(feature = "remote-index")]
use std::collections::HashMap;
#[cfg(feature = "remote-index")]
use std::sync::Arc;
#[cfg(feature = "remote-index")]
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD_NO_PAD;
use bytes::Bytes;
use crab_storage::{StorageError, Store, StoreLayout};
#[cfg(feature = "remote-index")]
use crab_xet::hash::MerkleHash;
use object_store::path::Path as ObjectPath;
use serde::{Deserialize, Serialize};

#[cfg(feature = "remote-index")]
use super::GitCatalogVisibilityIndex;
use super::{
    GIT_VISIBILITY_INDEX_VERSION, GitVisibilityEdit, GitVisibilityIndex,
    MAX_GIT_VISIBILITY_INDEX_BYTES, MAX_GIT_VISIBILITY_OBJECTS, MAX_GIT_VISIBILITY_REFS,
    validate_hash, validate_oid,
};
use crate::error::Result;
use crate::manifests::Manifest;
use crate::ref_journal::RefJournalEdit;

/// Stored format used to satisfy a visibility read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitVisibilityFormat {
    /// Catalog-ordinal v1 proof with no independent OID dictionary.
    CatalogV1,
    /// Digest-bound v1 proof with an embedded OID dictionary.
    DigestV1,
}

/// Validated visibility proof and its stored format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitVisibilityRead {
    /// Normalized current-format proof.
    pub index: GitVisibilityIndex,
    /// Stored format that supplied the proof.
    pub format: GitVisibilityFormat,
}

/// Lazy catalog-bound visibility proof and its storage format.
#[cfg(feature = "remote-index")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitCatalogVisibilityRead {
    /// Ordinal proof that has not materialized the catalog OID dictionary.
    pub index: GitCatalogVisibilityIndex,
    /// Stored format that supplied the proof.
    pub format: GitVisibilityFormat,
}

// The digest-bound v1 shape stores a sorted hexadecimal dictionary. Reads
// normalize it without expanding per-ref OID ownership.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GitVisibilityDictionaryV1 {
    version: u32,
    generation: u64,
    pack_index_hash: String,
    git_validation_digest: String,
    objects: Vec<String>,
    refs: BTreeMap<String, GitVisibilityStoredClosureV1>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GitVisibilityDigestV1 {
    version: u32,
    generation: u64,
    pack_index_hash: String,
    git_validation_digest: String,
    objects: Vec<String>,
    refs: BTreeMap<String, GitVisibilityStoredClosureV1>,
    transitions: BTreeMap<String, Vec<GitVisibilityTransitionOidV1>>,
    incremental_history: BTreeMap<String, Vec<GitVisibilityTransitionOidV1>>,
}

#[cfg(feature = "remote-index")]
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GitVisibilityCatalogV1 {
    version: u32,
    generation: u64,
    pack_index_hash: String,
    git_validation_digest: String,
    catalog_digest: String,
    object_count: u64,
    refs: BTreeMap<String, GitVisibilityStoredClosureV1>,
    transitions: BTreeMap<String, Vec<GitVisibilityTransitionOrdinalV1>>,
    incremental_history: BTreeMap<String, Vec<GitVisibilityTransitionOrdinalV1>>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GitVisibilityTransitionOidV1 {
    from_oid: String,
    to_oid: String,
    objects: GitVisibilityStoredClosureV1,
}

#[cfg(feature = "remote-index")]
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GitVisibilityTransitionOrdinalV1 {
    from_ordinal: u32,
    to_ordinal: u32,
    objects: GitVisibilityStoredClosureV1,
}

#[cfg(feature = "remote-index")]
const GIT_VISIBILITY_PENDING_VERSION: u32 = 1;

#[cfg(feature = "remote-index")]
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GitVisibilityPending {
    version: u32,
    target_generation: u64,
    target_pack_index_hash: String,
    target_git_validation_digest: String,
    base_generation: u64,
    base_pack_index_hash: String,
    base_git_validation_digest: String,
    base_catalog_digest: String,
    base_object_count: u64,
    edits: Vec<GitVisibilityPendingEdit>,
}

#[cfg(feature = "remote-index")]
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GitVisibilityPendingEdit {
    ref_name: String,
    old_oid: Option<String>,
    new_oid: Option<String>,
    visibility_evidence_hash: Option<String>,
}

#[cfg(feature = "remote-index")]
struct ResolvedGitVisibilityPendingEdit {
    ref_name: String,
    old_oid: Option<[u8; 20]>,
    source_oid: Option<[u8; 20]>,
    new_oid: Option<[u8; 20]>,
    base_ref_name: Option<String>,
    evidence: Option<GitVisibilityEdit>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum GitVisibilityStoredClosureV1 {
    Sparse(Vec<u32>),
    Bitmap(String),
}

impl GitVisibilityDictionaryV1 {
    fn from_index(index: &GitVisibilityIndex) -> Result<Self> {
        index.validate()?;
        let mut used = vec![false; index.objects.len()];
        for closure in index.refs.values() {
            for position in closure.positions() {
                let position = usize::try_from(position).map_err(|_| {
                    super::corrupt("visibility closure position cannot be represented")
                })?;
                let covered = used.get_mut(position).ok_or_else(|| {
                    super::corrupt("visibility closure position is outside its dictionary")
                })?;
                *covered = true;
            }
        }
        let mut ordered = index
            .objects
            .iter()
            .copied()
            .enumerate()
            .filter(|(position, _)| used[*position])
            .collect::<Vec<_>>();
        ordered.sort_unstable_by_key(|(_, oid)| *oid);
        let mut remapped = vec![None; index.objects.len()];
        let mut objects = Vec::with_capacity(ordered.len());
        for (new_position, (old_position, oid)) in ordered.into_iter().enumerate() {
            let new_position = u32::try_from(new_position)
                .map_err(|_| super::corrupt("visibility object dictionary is too large"))?;
            remapped[old_position] = Some(new_position);
            objects.push(super::encode_oid(&oid));
        }
        let refs = index
            .refs
            .iter()
            .map(|(name, closure)| {
                let positions = closure
                    .positions()
                    .into_iter()
                    .map(|position| {
                        usize::try_from(position)
                            .ok()
                            .and_then(|position| remapped.get(position).copied().flatten())
                            .ok_or_else(|| {
                                super::corrupt(
                                    "visibility closure position is outside its dictionary",
                                )
                            })
                    })
                    .collect::<Result<Vec<_>>>()?;
                let mut positions = positions;
                positions.sort_unstable();
                Ok((
                    name.clone(),
                    GitVisibilityStoredClosureV1::from_positions(positions, objects.len())?,
                ))
            })
            .collect::<Result<BTreeMap<_, _>>>()?;
        Ok(Self {
            version: GIT_VISIBILITY_INDEX_VERSION,
            generation: index.generation,
            pack_index_hash: index.pack_index_hash.clone(),
            git_validation_digest: index.git_validation_digest.clone(),
            objects,
            refs,
        })
    }

    fn into_index(self) -> Result<GitVisibilityIndex> {
        if self.version != GIT_VISIBILITY_INDEX_VERSION {
            return Err(super::corrupt(
                "visibility index storage version is unsupported",
            ));
        }
        if !(self.pack_index_hash.is_empty() && self.refs.is_empty()) {
            validate_hash(&self.pack_index_hash, "pack index hash")?;
        }
        validate_hash(&self.git_validation_digest, "Git validation digest")?;
        if self.objects.len() as u64 > MAX_GIT_VISIBILITY_OBJECTS {
            return Err(super::corrupt(
                "visibility object dictionary contains too many objects",
            ));
        }
        let mut previous: Option<&str> = None;
        for oid in &self.objects {
            validate_oid(oid)?;
            if previous.is_some_and(|value| value >= oid.as_str()) {
                return Err(super::corrupt(
                    "visibility object dictionary must be sorted and deduplicated",
                ));
            }
            previous = Some(oid.as_str());
        }
        if self.refs.len() > MAX_GIT_VISIBILITY_REFS {
            return Err(super::corrupt("visibility index contains too many refs"));
        }
        let objects = self
            .objects
            .iter()
            .map(|oid| super::decode_oid(oid))
            .collect::<Result<Vec<_>>>()?;
        let mut covered = vec![false; objects.len()];
        let refs = self
            .refs
            .into_iter()
            .map(|(name, closure)| {
                if name.is_empty() || name.bytes().any(|byte| byte.is_ascii_control()) {
                    return Err(super::corrupt(
                        "visibility index contains an invalid ref name",
                    ));
                }
                let positions = closure.into_positions(objects.len())?;
                let mut prior_position = None;
                let positions = positions
                    .into_iter()
                    .map(|position| {
                        if prior_position.is_some_and(|prior| prior >= position) {
                            return Err(super::corrupt(
                                "visibility closure positions must be sorted and deduplicated",
                            ));
                        }
                        prior_position = Some(position);
                        let position = usize::try_from(position).map_err(|_| {
                            super::corrupt("visibility closure position cannot be represented")
                        })?;
                        objects.get(position).ok_or_else(|| {
                            super::corrupt("visibility closure position is outside its dictionary")
                        })?;
                        covered[position] = true;
                        u32::try_from(position).map_err(|_| {
                            super::corrupt("visibility closure position cannot be represented")
                        })
                    })
                    .collect::<Result<Vec<_>>>()?;
                Ok((
                    name,
                    super::GitVisibilityClosure::from_positions(positions, objects.len())?,
                ))
            })
            .collect::<Result<BTreeMap<_, _>>>()?;
        if covered.iter().any(|covered| !covered) {
            return Err(super::corrupt(
                "visibility object dictionary contains an unreferenced object",
            ));
        }
        GitVisibilityIndex::from_parts(
            GIT_VISIBILITY_INDEX_VERSION,
            self.generation,
            self.pack_index_hash,
            self.git_validation_digest,
            objects,
            refs,
            BTreeMap::new(),
        )
    }
}

impl GitVisibilityDigestV1 {
    fn from_index(index: &GitVisibilityIndex) -> Result<Self> {
        let encoded = GitVisibilityDictionaryV1::from_index(index)?;
        let positions = encoded
            .objects
            .iter()
            .enumerate()
            .map(|(position, oid)| {
                u32::try_from(position)
                    .map(|position| (oid.as_str(), position))
                    .map_err(|_| super::corrupt("visibility object dictionary is too large"))
            })
            .collect::<Result<BTreeMap<_, _>>>()?;
        let encode_transitions = |source: &BTreeMap<
            String,
            Vec<super::GitVisibilityTransition>,
        >| {
            source
                .iter()
                .map(|(name, transitions)| {
                    let transitions = transitions
                        .iter()
                        .map(|transition| {
                            let mut objects = transition
                                .objects
                                .positions()
                                .into_iter()
                                .map(|position| {
                                    usize::try_from(position)
                                        .ok()
                                        .and_then(|position| index.objects.get(position))
                                        .map(super::encode_oid)
                                        .and_then(|oid| positions.get(oid.as_str()).copied())
                                        .ok_or_else(|| {
                                            super::corrupt("visibility transition object is absent")
                                        })
                                })
                                .collect::<Result<Vec<_>>>()?;
                            objects.sort_unstable();
                            Ok(GitVisibilityTransitionOidV1 {
                                from_oid: super::encode_oid(&transition.from_oid),
                                to_oid: super::encode_oid(&transition.to_oid),
                                objects: GitVisibilityStoredClosureV1::from_positions(
                                    objects,
                                    encoded.objects.len(),
                                )?,
                            })
                        })
                        .collect::<Result<Vec<_>>>()?;
                    Ok((name.clone(), transitions))
                })
                .collect::<Result<_>>()
        };
        let transitions = encode_transitions(&index.transitions)?;
        let incremental_history = encode_transitions(&index.incremental_history)?;
        Ok(Self {
            version: GIT_VISIBILITY_INDEX_VERSION,
            generation: encoded.generation,
            pack_index_hash: encoded.pack_index_hash,
            git_validation_digest: encoded.git_validation_digest,
            objects: encoded.objects,
            refs: encoded.refs,
            transitions,
            incremental_history,
        })
    }

    fn into_index(self) -> Result<GitVisibilityIndex> {
        if self.version != GIT_VISIBILITY_INDEX_VERSION {
            return Err(super::corrupt(
                "visibility index storage version is unsupported",
            ));
        }
        let object_count = self.objects.len();
        let decode_transitions = |source: BTreeMap<String, Vec<GitVisibilityTransitionOidV1>>| {
            source
                .into_iter()
                .map(|(name, transitions)| {
                    let transitions = transitions
                        .into_iter()
                        .map(|transition| {
                            Ok(super::GitVisibilityTransition {
                                from_oid: super::decode_oid(&transition.from_oid)?,
                                to_oid: super::decode_oid(&transition.to_oid)?,
                                objects: super::GitVisibilityClosure::from_positions(
                                    transition.objects.into_positions(object_count)?,
                                    object_count,
                                )?,
                            })
                        })
                        .collect::<Result<Vec<_>>>()?;
                    Ok((name, transitions))
                })
                .collect::<Result<_>>()
        };
        let transitions = decode_transitions(self.transitions)?;
        let incremental_history = decode_transitions(self.incremental_history)?;
        let mut index = GitVisibilityDictionaryV1 {
            version: GIT_VISIBILITY_INDEX_VERSION,
            generation: self.generation,
            pack_index_hash: self.pack_index_hash,
            git_validation_digest: self.git_validation_digest,
            objects: self.objects,
            refs: self.refs,
        }
        .into_index()?;
        index.transitions = transitions;
        index.incremental_history = incremental_history;
        index.validate()?;
        Ok(index)
    }
}

#[cfg(feature = "remote-index")]
impl GitVisibilityCatalogV1 {
    fn validate_binding(
        &self,
        generation: u64,
        pack_index_hash: &str,
        git_validation_digest: &str,
    ) -> Result<crate::git_object_locator::GitObjectCatalogIdentity> {
        if self.version != GIT_VISIBILITY_INDEX_VERSION {
            return Err(super::corrupt(
                "visibility index storage version is unsupported",
            ));
        }
        validate_hash(&self.pack_index_hash, "pack index hash")?;
        validate_hash(&self.git_validation_digest, "Git validation digest")?;
        validate_hash(&self.catalog_digest, "Git object catalog digest")?;
        if self.generation != generation
            || self.pack_index_hash != pack_index_hash
            || self.git_validation_digest != git_validation_digest
        {
            return Err(super::corrupt(
                "visibility index does not match its immutable identity",
            ));
        }
        let object_count = usize::try_from(self.object_count)
            .map_err(|_| super::corrupt("Git object catalog count cannot be represented"))?;
        if self.object_count > MAX_GIT_VISIBILITY_OBJECTS || self.object_count > u64::from(u32::MAX)
        {
            return Err(super::corrupt("Git object catalog is too large"));
        }
        if self.refs.len() > MAX_GIT_VISIBILITY_REFS {
            return Err(super::corrupt("visibility index contains too many refs"));
        }
        let decode_closure = |closure: &GitVisibilityStoredClosureV1| {
            let positions = closure.clone().into_positions(object_count)?;
            let normalized = super::GitVisibilityClosure::from_positions(positions, object_count)?;
            normalized.validate(object_count)?;
            Ok::<_, crate::error::MetadataError>(normalized)
        };
        let refs = self
            .refs
            .iter()
            .map(|(name, closure)| {
                super::validate_ref_name(name)?;
                Ok((name, decode_closure(closure)?))
            })
            .collect::<Result<BTreeMap<_, _>>>()?;
        if self.transitions.len() > self.refs.len()
            || self
                .transitions
                .keys()
                .any(|name| !self.refs.contains_key(name))
        {
            return Err(super::corrupt(
                "visibility transitions do not match their refs",
            ));
        }
        for (name, transitions) in &self.transitions {
            if transitions.len() > super::MAX_VISIBILITY_TRANSITIONS_PER_REF {
                return Err(super::corrupt(
                    "visibility transitions exceed the per-ref limit",
                ));
            }
            let reference = refs
                .get(name)
                .ok_or_else(|| super::corrupt("visibility transition ref closure is absent"))?;
            for transition in transitions {
                let from = transition.from_ordinal;
                let to = transition.to_ordinal;
                if u64::from(from) >= self.object_count
                    || u64::from(to) >= self.object_count
                    || !reference.contains(from)
                    || !reference.contains(to)
                {
                    return Err(super::corrupt(
                        "visibility transition endpoint is outside its ref closure",
                    ));
                }
                let objects = decode_closure(&transition.objects)?;
                if objects
                    .positions()
                    .into_iter()
                    .any(|position| !reference.contains(position))
                {
                    return Err(super::corrupt(
                        "visibility transition objects are outside their ref closure",
                    ));
                }
            }
        }
        if self.incremental_history.len() > self.refs.len()
            || self
                .incremental_history
                .keys()
                .any(|name| !self.refs.contains_key(name))
        {
            return Err(super::corrupt(
                "incremental visibility history does not match its refs",
            ));
        }
        for (name, transitions) in &self.incremental_history {
            if transitions.len() > super::MAX_VISIBILITY_HISTORY_TRANSITIONS_PER_REF {
                return Err(super::corrupt(
                    "incremental visibility history exceeds the per-ref limit",
                ));
            }
            let reference = refs.get(name).ok_or_else(|| {
                super::corrupt("incremental visibility history ref closure is absent")
            })?;
            for transition in transitions {
                let from = transition.from_ordinal;
                let to = transition.to_ordinal;
                if u64::from(from) >= self.object_count
                    || u64::from(to) >= self.object_count
                    || !reference.contains(from)
                    || !reference.contains(to)
                {
                    return Err(super::corrupt(
                        "incremental visibility history endpoint is outside its ref closure",
                    ));
                }
                let objects = decode_closure(&transition.objects)?;
                if objects
                    .positions()
                    .into_iter()
                    .any(|position| !reference.contains(position))
                {
                    return Err(super::corrupt(
                        "incremental visibility history objects are outside its ref closure",
                    ));
                }
            }
        }
        Ok(crate::git_object_locator::GitObjectCatalogIdentity {
            generation: self.generation,
            pack_index_hash: MerkleHash::from_hex(&self.pack_index_hash)
                .map_err(|_| super::corrupt("invalid pack index hash"))?,
            object_count: self.object_count,
            catalog_digest: MerkleHash::from_hex(&self.catalog_digest)
                .map_err(|_| super::corrupt("invalid catalog digest"))?,
        })
    }

    fn from_index(
        index: &GitVisibilityIndex,
        catalog: &[[u8; 20]],
        identity: crate::git_object_locator::GitObjectCatalogIdentity,
    ) -> Result<Self> {
        index.validate()?;
        if identity.generation != index.generation
            || identity.pack_index_hash.to_string() != index.pack_index_hash
            || identity.object_count != catalog.len() as u64
        {
            return Err(super::corrupt(
                "visibility index does not match its Git object catalog",
            ));
        }
        let positions = catalog
            .iter()
            .copied()
            .enumerate()
            .map(|(position, oid)| {
                u32::try_from(position)
                    .map(|position| (oid, position))
                    .map_err(|_| super::corrupt("Git object catalog is too large"))
            })
            .collect::<Result<std::collections::HashMap<_, _>>>()?;
        if positions.len() != catalog.len() {
            return Err(super::corrupt(
                "Git object catalog contains duplicate object IDs",
            ));
        }
        let remap = |closure: &super::GitVisibilityClosure| {
            let mut ordinals = closure
                .positions()
                .into_iter()
                .map(|position| {
                    usize::try_from(position)
                        .ok()
                        .and_then(|position| index.objects.get(position))
                        .and_then(|oid| positions.get(oid))
                        .copied()
                        .ok_or_else(|| {
                            super::corrupt(
                                "visibility object is absent from its Git object catalog",
                            )
                        })
                })
                .collect::<Result<Vec<_>>>()?;
            ordinals.sort_unstable();
            GitVisibilityStoredClosureV1::from_positions(ordinals, catalog.len())
        };
        let refs = index
            .refs
            .iter()
            .map(|(name, closure)| Ok((name.clone(), remap(closure)?)))
            .collect::<Result<_>>()?;
        let encode_transitions = |source: &BTreeMap<
            String,
            Vec<super::GitVisibilityTransition>,
        >| {
            source
                    .iter()
                    .map(|(name, transitions)| {
                        let transitions = transitions
                            .iter()
                            .map(|transition| {
                                Ok(GitVisibilityTransitionOrdinalV1 {
                                    from_ordinal: positions
                                        .get(&transition.from_oid)
                                        .copied()
                                        .ok_or_else(|| {
                                            super::corrupt(
                                                "visibility transition base is absent from its catalog",
                                            )
                                        })?,
                                    to_ordinal: positions
                                        .get(&transition.to_oid)
                                        .copied()
                                        .ok_or_else(|| {
                                            super::corrupt(
                                                "visibility transition target is absent from its catalog",
                                            )
                                        })?,
                                    objects: remap(&transition.objects)?,
                                })
                            })
                            .collect::<Result<Vec<_>>>()?;
                        Ok((name.clone(), transitions))
                    })
                    .collect::<Result<_>>()
        };
        let transitions = encode_transitions(&index.transitions)?;
        let incremental_history = encode_transitions(&index.incremental_history)?;
        Ok(Self {
            version: GIT_VISIBILITY_INDEX_VERSION,
            generation: index.generation,
            pack_index_hash: index.pack_index_hash.clone(),
            git_validation_digest: index.git_validation_digest.clone(),
            catalog_digest: identity.catalog_digest.to_string(),
            object_count: identity.object_count,
            refs,
            transitions,
            incremental_history,
        })
    }

    fn into_catalog_index(self) -> Result<super::GitCatalogVisibilityIndex> {
        if self.version != GIT_VISIBILITY_INDEX_VERSION {
            return Err(super::corrupt(
                "visibility index storage version is unsupported",
            ));
        }
        validate_hash(&self.pack_index_hash, "pack index hash")?;
        validate_hash(&self.git_validation_digest, "Git validation digest")?;
        validate_hash(&self.catalog_digest, "Git object catalog digest")?;
        let object_count = usize::try_from(self.object_count)
            .map_err(|_| super::corrupt("Git object catalog count cannot be represented"))?;
        if self.object_count > MAX_GIT_VISIBILITY_OBJECTS {
            return Err(super::corrupt(
                "visibility object dictionary contains too many objects",
            ));
        }
        let refs = self
            .refs
            .into_iter()
            .map(|(name, closure)| {
                Ok((
                    name,
                    super::GitVisibilityClosure::from_positions(
                        closure.into_positions(object_count)?,
                        object_count,
                    )?,
                ))
            })
            .collect::<Result<_>>()?;
        let decode_transitions = |source: BTreeMap<
            String,
            Vec<GitVisibilityTransitionOrdinalV1>,
        >| {
            source
                .into_iter()
                .map(|(name, transitions)| {
                    let transitions = transitions
                        .into_iter()
                        .map(|transition| {
                            if usize::try_from(transition.from_ordinal).ok() >= Some(object_count)
                                || usize::try_from(transition.to_ordinal).ok() >= Some(object_count)
                            {
                                return Err(super::corrupt(
                                    "visibility transition endpoint is outside its catalog",
                                ));
                            }
                            Ok(super::GitCatalogVisibilityTransition {
                                from_ordinal: transition.from_ordinal,
                                to_ordinal: transition.to_ordinal,
                                objects: super::GitVisibilityClosure::from_positions(
                                    transition.objects.into_positions(object_count)?,
                                    object_count,
                                )?,
                            })
                        })
                        .collect::<Result<Vec<_>>>()?;
                    Ok((name, transitions))
                })
                .collect::<Result<_>>()
        };
        let transitions = decode_transitions(self.transitions)?;
        let incremental_history = decode_transitions(self.incremental_history)?;
        super::GitCatalogVisibilityIndex::from_parts(
            self.generation,
            self.pack_index_hash,
            self.git_validation_digest,
            self.catalog_digest,
            self.object_count,
            refs,
            transitions,
            incremental_history,
        )
    }

    fn from_catalog_index(index: &super::GitCatalogVisibilityIndex) -> Result<Self> {
        index.validate()?;
        let object_count = usize::try_from(index.object_count)
            .map_err(|_| super::corrupt("Git object catalog count cannot be represented"))?;
        let encode_closure = |closure: &super::GitVisibilityClosure| {
            GitVisibilityStoredClosureV1::from_positions(closure.positions(), object_count)
        };
        let encode_transitions =
            |source: &BTreeMap<String, Vec<super::GitCatalogVisibilityTransition>>| {
                source
                    .iter()
                    .map(|(name, transitions)| {
                        let transitions = transitions
                            .iter()
                            .map(|transition| {
                                Ok(GitVisibilityTransitionOrdinalV1 {
                                    from_ordinal: transition.from_ordinal,
                                    to_ordinal: transition.to_ordinal,
                                    objects: encode_closure(&transition.objects)?,
                                })
                            })
                            .collect::<Result<Vec<_>>>()?;
                        Ok((name.clone(), transitions))
                    })
                    .collect::<Result<BTreeMap<_, _>>>()
            };
        let refs = index
            .refs
            .iter()
            .map(|(name, closure)| Ok((name.clone(), encode_closure(closure)?)))
            .collect::<Result<BTreeMap<_, _>>>()?;
        Ok(Self {
            version: GIT_VISIBILITY_INDEX_VERSION,
            generation: index.generation,
            pack_index_hash: index.pack_index_hash.clone(),
            git_validation_digest: index.git_validation_digest.clone(),
            catalog_digest: index.catalog_digest.clone(),
            object_count: index.object_count,
            refs,
            transitions: encode_transitions(&index.transitions)?,
            incremental_history: encode_transitions(&index.incremental_history)?,
        })
    }

    fn into_index(self, catalog: Vec<[u8; 20]>) -> Result<GitVisibilityIndex> {
        if self.version != GIT_VISIBILITY_INDEX_VERSION {
            return Err(super::corrupt(
                "visibility index storage version is unsupported",
            ));
        }
        validate_hash(&self.pack_index_hash, "pack index hash")?;
        validate_hash(&self.git_validation_digest, "Git validation digest")?;
        validate_hash(&self.catalog_digest, "Git object catalog digest")?;
        let object_count = usize::try_from(self.object_count)
            .map_err(|_| super::corrupt("Git object catalog count cannot be represented"))?;
        if object_count != catalog.len() || self.object_count > MAX_GIT_VISIBILITY_OBJECTS {
            return Err(super::corrupt(
                "visibility index object count does not match its Git object catalog",
            ));
        }
        let refs = self
            .refs
            .into_iter()
            .map(|(name, closure)| {
                Ok((
                    name,
                    super::GitVisibilityClosure::from_positions(
                        closure.into_positions(object_count)?,
                        object_count,
                    )?,
                ))
            })
            .collect::<Result<_>>()?;
        let decode_transitions = |source: BTreeMap<
            String,
            Vec<GitVisibilityTransitionOrdinalV1>,
        >| {
            source
                .into_iter()
                .map(|(name, transitions)| {
                    let transitions = transitions
                        .into_iter()
                        .map(|transition| {
                            let from_oid = catalog
                                .get(transition.from_ordinal as usize)
                                .copied()
                                .ok_or_else(|| {
                                super::corrupt("visibility transition base is outside its catalog")
                            })?;
                            let to_oid = catalog
                                .get(transition.to_ordinal as usize)
                                .copied()
                                .ok_or_else(|| {
                                    super::corrupt(
                                        "visibility transition target is outside its catalog",
                                    )
                                })?;
                            Ok(super::GitVisibilityTransition {
                                from_oid,
                                to_oid,
                                objects: super::GitVisibilityClosure::from_positions(
                                    transition.objects.into_positions(object_count)?,
                                    object_count,
                                )?,
                            })
                        })
                        .collect::<Result<Vec<_>>>()?;
                    Ok((name, transitions))
                })
                .collect::<Result<_>>()
        };
        let transitions = decode_transitions(self.transitions)?;
        let incremental_history = decode_transitions(self.incremental_history)?;
        let mut index = GitVisibilityIndex::from_parts(
            GIT_VISIBILITY_INDEX_VERSION,
            self.generation,
            self.pack_index_hash,
            self.git_validation_digest,
            catalog,
            refs,
            transitions,
        )?;
        index.incremental_history = incremental_history;
        index.validate()?;
        Ok(index)
    }
}

impl GitVisibilityStoredClosureV1 {
    fn from_positions(positions: Vec<u32>, object_count: usize) -> Result<Self> {
        let bitmap_len = object_count.div_ceil(8);
        let bitmap_encoded_len = bitmap_len
            .checked_div(3)
            .and_then(|groups| groups.checked_mul(4))
            .and_then(|size| {
                size.checked_add(match bitmap_len % 3 {
                    0 => 0,
                    1 => 2,
                    _ => 3,
                })
            })
            .ok_or_else(|| super::corrupt("visibility closure bitmap size overflows"))?;
        let sparse_encoded_len = positions
            .iter()
            .try_fold(positions.len().saturating_sub(1), |size, position| {
                size.checked_add(decimal_digits(*position))
            });
        let sparse_encoded_len = sparse_encoded_len
            .ok_or_else(|| super::corrupt("visibility sparse closure size overflows"))?;
        if bitmap_encoded_len >= sparse_encoded_len {
            return Ok(Self::Sparse(positions));
        }

        let mut bitmap = vec![0_u8; bitmap_len];
        for position in positions {
            let position = usize::try_from(position)
                .map_err(|_| super::corrupt("visibility closure position cannot be represented"))?;
            let byte = bitmap.get_mut(position / 8).ok_or_else(|| {
                super::corrupt("visibility closure position is outside its dictionary")
            })?;
            *byte |= 1 << (position % 8);
        }
        Ok(Self::Bitmap(STANDARD_NO_PAD.encode(bitmap)))
    }

    fn into_positions(self, object_count: usize) -> Result<Vec<u32>> {
        match self {
            Self::Sparse(positions) => Ok(positions),
            Self::Bitmap(encoded) => {
                let bitmap = STANDARD_NO_PAD
                    .decode(&encoded)
                    .map_err(|_| super::corrupt("visibility closure bitmap is not valid base64"))?;
                if STANDARD_NO_PAD.encode(&bitmap) != encoded {
                    return Err(super::corrupt(
                        "visibility closure bitmap is not canonical base64",
                    ));
                }
                let expected_len = object_count.div_ceil(8);
                if bitmap.len() != expected_len {
                    return Err(super::corrupt(
                        "visibility closure bitmap length does not match its dictionary",
                    ));
                }
                if let Some(last) = bitmap.last()
                    && !object_count.is_multiple_of(8)
                    && last >> (object_count % 8) != 0
                {
                    return Err(super::corrupt(
                        "visibility closure bitmap sets a position outside its dictionary",
                    ));
                }
                let position_count = bitmap.iter().try_fold(0_u64, |count, byte| {
                    count.checked_add(u64::from(byte.count_ones()))
                });
                let position_count = position_count
                    .and_then(|count| usize::try_from(count).ok())
                    .ok_or_else(|| {
                        super::corrupt("visibility closure object count cannot be represented")
                    })?;
                let mut positions = Vec::with_capacity(position_count);
                for (byte_index, byte) in bitmap.iter().enumerate() {
                    for bit_index in 0..8 {
                        if byte & (1 << bit_index) == 0 {
                            continue;
                        }
                        let position = byte_index
                            .checked_mul(8)
                            .and_then(|position| position.checked_add(bit_index))
                            .and_then(|position| u32::try_from(position).ok())
                            .ok_or_else(|| {
                                super::corrupt("visibility closure position cannot be represented")
                            })?;
                        positions.push(position);
                    }
                }
                Ok(positions)
            }
        }
    }
}

fn decimal_digits(mut value: u32) -> usize {
    let mut digits = 1;
    while value >= 10 {
        value /= 10;
        digits += 1;
    }
    digits
}

async fn read_bounded(store: &Store, path: &ObjectPath) -> Result<Bytes> {
    let metadata = store.head(path).await?;
    if metadata.size > MAX_GIT_VISIBILITY_INDEX_BYTES {
        return Err(crate::error::MetadataError::CorruptObject {
            path: path.as_ref().to_owned(),
            reason: format!(
                "visibility index is {} bytes; maximum is {}",
                metadata.size, MAX_GIT_VISIBILITY_INDEX_BYTES
            ),
        });
    }
    let (body, _) = store
        .get_with_etag_bounded(path, MAX_GIT_VISIBILITY_INDEX_BYTES)
        .await?;
    if body.len() as u64 > MAX_GIT_VISIBILITY_INDEX_BYTES {
        return Err(crate::error::MetadataError::CorruptObject {
            path: path.as_ref().to_owned(),
            reason: format!(
                "visibility index body exceeds {} bytes",
                MAX_GIT_VISIBILITY_INDEX_BYTES
            ),
        });
    }
    Ok(body)
}

fn decode_digest_bound(
    body: &[u8],
    path: &ObjectPath,
) -> Result<(GitVisibilityIndex, GitVisibilityFormat)> {
    let index: GitVisibilityDigestV1 = serde_json::from_slice(body).map_err(|error| {
        crate::error::MetadataError::CorruptObject {
            path: path.as_ref().to_owned(),
            reason: format!("invalid visibility index JSON: {error}"),
        }
    })?;
    index
        .into_index()
        .map(|index| (index, GitVisibilityFormat::DigestV1))
}

#[cfg(feature = "remote-index")]
async fn read_catalog_bound(
    store: &Store,
    router: &StoreLayout<Store>,
    generation: u64,
    pack_index_hash: &str,
    git_validation_digest: &str,
) -> Result<(GitVisibilityIndex, GitVisibilityFormat)> {
    let path = router.git_visibility_catalog_path(git_validation_digest);
    let body = read_bounded(store, &path).await?;
    let stored: GitVisibilityCatalogV1 = serde_json::from_slice(&body).map_err(|error| {
        crate::error::MetadataError::CorruptObject {
            path: path.as_ref().to_owned(),
            reason: format!("invalid catalog visibility index JSON: {error}"),
        }
    })?;
    let identity = catalog_identity(&stored, generation, pack_index_hash, git_validation_digest)?;
    let session = crate::git_object_locator::GitObjectLocatorSession::open_for_catalog(
        Arc::clone(store.inner()),
        router.repo_prefix(),
        identity,
        Duration::from_secs(60 * 60),
    )
    .await?;
    let catalog = session.all_object_ids_and_close().await?;
    let index = stored.into_index(catalog)?;
    index.validate_identity(generation, pack_index_hash, git_validation_digest)?;
    Ok((index, GitVisibilityFormat::CatalogV1))
}

#[cfg(feature = "remote-index")]
async fn read_catalog_bound_lazy(
    store: &Store,
    router: &StoreLayout<Store>,
    generation: u64,
    pack_index_hash: &str,
    git_validation_digest: &str,
) -> Result<(GitCatalogVisibilityIndex, GitVisibilityFormat)> {
    let path = router.git_visibility_catalog_path(git_validation_digest);
    let body = read_bounded(store, &path).await?;
    let stored: GitVisibilityCatalogV1 = serde_json::from_slice(&body).map_err(|error| {
        crate::error::MetadataError::CorruptObject {
            path: path.as_ref().to_owned(),
            reason: format!("invalid catalog visibility index JSON: {error}"),
        }
    })?;
    stored.validate_binding(generation, pack_index_hash, git_validation_digest)?;
    Ok((stored.into_catalog_index()?, GitVisibilityFormat::CatalogV1))
}

#[cfg(feature = "remote-index")]
fn catalog_identity(
    stored: &GitVisibilityCatalogV1,
    generation: u64,
    pack_index_hash: &str,
    git_validation_digest: &str,
) -> Result<crate::git_object_locator::GitObjectCatalogIdentity> {
    stored.validate_binding(generation, pack_index_hash, git_validation_digest)
}

/// Check a catalog proof without materializing the complete ordinal list.
///
/// Push and owner admission only need to know whether an immutable catalog v1
/// proof is already bound to the published catalog. Full ordinal
/// materialization remains in `read_catalog_bound` for authorization and
/// compaction paths that actually need object IDs.
#[cfg(feature = "remote-index")]
async fn catalog_bound_exists_for_identity(
    store: &Store,
    router: &StoreLayout<Store>,
    generation: u64,
    pack_index_hash: &str,
    git_validation_digest: &str,
) -> Result<bool> {
    let Some(identity) = read_catalog_identity(
        store,
        router,
        generation,
        pack_index_hash,
        git_validation_digest,
    )
    .await?
    else {
        return Ok(false);
    };
    if catalog_checkpoint_marker_matches(store, router, identity).await? {
        return Ok(true);
    }
    let session = crate::git_object_locator::GitObjectLocatorSession::open_for_catalog(
        Arc::clone(store.inner()),
        router.repo_prefix(),
        identity,
        Duration::from_secs(60 * 60),
    )
    .await?;
    let matches = session.catalog_identity() == Some(identity);
    session.close().await?;
    if matches {
        write_catalog_checkpoint_marker(store, router, identity).await?;
    }
    Ok(matches)
}

#[cfg(feature = "remote-index")]
async fn read_catalog_identity(
    store: &Store,
    router: &StoreLayout<Store>,
    generation: u64,
    pack_index_hash: &str,
    git_validation_digest: &str,
) -> Result<Option<crate::git_object_locator::GitObjectCatalogIdentity>> {
    let path = router.git_visibility_catalog_path(git_validation_digest);
    let body = match read_bounded(store, &path).await {
        Ok(body) => body,
        Err(crate::error::MetadataError::Storage {
            source: StorageError::NotFound { .. },
        }) => return Ok(None),
        Err(error) => return Err(error),
    };
    let stored: GitVisibilityCatalogV1 = serde_json::from_slice(&body).map_err(|error| {
        crate::error::MetadataError::CorruptObject {
            path: path.as_ref().to_owned(),
            reason: format!("invalid catalog visibility index JSON: {error}"),
        }
    })?;
    catalog_identity(&stored, generation, pack_index_hash, git_validation_digest).map(Some)
}

#[cfg(feature = "remote-index")]
async fn catalog_bound_exists(
    store: &Store,
    router: &StoreLayout<Store>,
    manifest: &Manifest,
) -> Result<bool> {
    catalog_bound_exists_for_identity(
        store,
        router,
        manifest.generation,
        &manifest.pack_index_hash,
        &manifest.git_validation_digest,
    )
    .await
}

/// Check whether the catalog-bound v1 visibility proof is published.
///
/// This validates the immutable proof and catalog checkpoint identity
/// without materializing the catalog's complete object-ID dictionary.
#[cfg(feature = "remote-index")]
pub async fn catalog_bound_available(
    store: &Store,
    router: &StoreLayout<Store>,
    generation: u64,
    pack_index_hash: &str,
    git_validation_digest: &str,
) -> Result<bool> {
    let Some(identity) = read_catalog_identity(
        store,
        router,
        generation,
        pack_index_hash,
        git_validation_digest,
    )
    .await?
    else {
        return Ok(false);
    };
    catalog_checkpoint_marker_matches(store, router, identity).await
}

/// Check whether a digest-bound visibility proof is present without reading its body.
///
/// Callers must still decode and validate the proof before using its contents.
pub async fn digest_bound_available(
    store: &Store,
    router: &StoreLayout<Store>,
    git_validation_digest: &str,
) -> Result<bool> {
    validate_hash(git_validation_digest, "Git validation digest")?;
    let path = router.git_visibility_path(git_validation_digest);
    match store.head(&path).await {
        Ok(metadata) if metadata.size <= MAX_GIT_VISIBILITY_INDEX_BYTES => Ok(true),
        Ok(metadata) => Err(crate::error::MetadataError::CorruptObject {
            path: path.as_ref().to_owned(),
            reason: format!(
                "visibility index is {} bytes; maximum is {}",
                metadata.size, MAX_GIT_VISIBILITY_INDEX_BYTES
            ),
        }),
        Err(StorageError::NotFound { .. }) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// Check the post-checkpoint marker without opening the large SlateDB catalog.
#[cfg(feature = "remote-index")]
async fn catalog_checkpoint_marker_matches(
    store: &Store,
    router: &StoreLayout<Store>,
    identity: crate::git_object_locator::GitObjectCatalogIdentity,
) -> Result<bool> {
    let path = ObjectPath::from(crate::git_object_locator::catalog_checkpoint_marker_path(
        router.repo_prefix(),
        identity.catalog_digest,
    ));
    let body = match store.get_with_etag(&path).await {
        Ok((body, _)) => body,
        Err(StorageError::NotFound { .. }) => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    let marker: crate::git_object_locator::CatalogCheckpointMarker = serde_json::from_slice(&body)
        .map_err(|error| crate::error::MetadataError::CorruptObject {
            path: path.as_ref().to_owned(),
            reason: format!("invalid catalog checkpoint marker JSON: {error}"),
        })?;
    Ok(marker.matches_identity(identity))
}

#[cfg(feature = "remote-index")]
async fn write_catalog_checkpoint_marker(
    store: &Store,
    router: &StoreLayout<Store>,
    identity: crate::git_object_locator::GitObjectCatalogIdentity,
) -> Result<()> {
    let path = ObjectPath::from(crate::git_object_locator::catalog_checkpoint_marker_path(
        router.repo_prefix(),
        identity.catalog_digest,
    ));
    let body = serde_json::to_vec(
        &crate::git_object_locator::CatalogCheckpointMarker::for_identity(identity),
    )
    .map_err(|error| {
        crate::error::MetadataError::Internal(format!(
            "catalog checkpoint marker serialize: {error}"
        ))
    })?;
    store
        .put(&path, Bytes::from(body))
        .await
        .map_err(Into::into)
}

async fn read_digest_bound(
    store: &Store,
    router: &StoreLayout<Store>,
    generation: u64,
    pack_index_hash: &str,
    git_validation_digest: &str,
) -> Result<(GitVisibilityIndex, GitVisibilityFormat)> {
    let path = router.git_visibility_path(git_validation_digest);
    let body = read_bounded(store, &path).await?;
    let (index, format) = decode_digest_bound(&body, &path)?;
    index.validate_identity(generation, pack_index_hash, git_validation_digest)?;
    Ok((index, format))
}

/// Read the canonical catalog-bound or digest-bound v1 proof.
pub async fn read_with_format(
    store: &Store,
    router: &StoreLayout<Store>,
    generation: u64,
    pack_index_hash: &str,
    git_validation_digest: &str,
) -> Result<GitVisibilityRead> {
    validate_hash(git_validation_digest, "Git validation digest")?;
    #[cfg(feature = "remote-index")]
    let missing_checkpoint = match read_catalog_bound(
        store,
        router,
        generation,
        pack_index_hash,
        git_validation_digest,
    )
    .await
    {
        Ok((index, format)) => return Ok(GitVisibilityRead { index, format }),
        Err(crate::error::MetadataError::Storage {
            source: StorageError::NotFound { .. },
        }) => None,
        Err(error @ crate::error::MetadataError::GitCatalogCheckpointMissing { .. }) => Some(error),
        Err(error) => return Err(error),
    };
    // Catalog checkpoints have bounded retention. The independently
    // validated digest proof keeps older manifest integrity readable.
    match read_digest_bound(
        store,
        router,
        generation,
        pack_index_hash,
        git_validation_digest,
    )
    .await
    {
        Ok((index, format)) => Ok(GitVisibilityRead { index, format }),
        #[cfg(feature = "remote-index")]
        Err(
            error @ crate::error::MetadataError::Storage {
                source: StorageError::NotFound { .. },
            },
        ) => Err(missing_checkpoint.unwrap_or(error)),
        Err(error) => Err(error),
    }
}

/// Read a catalog-bound v1 proof without materializing its OID dictionary.
#[cfg(feature = "remote-index")]
pub async fn read_catalog_with_format(
    store: &Store,
    router: &StoreLayout<Store>,
    generation: u64,
    pack_index_hash: &str,
    git_validation_digest: &str,
) -> Result<GitCatalogVisibilityRead> {
    validate_hash(git_validation_digest, "Git validation digest")?;
    let (index, format) = read_catalog_bound_lazy(
        store,
        router,
        generation,
        pack_index_hash,
        git_validation_digest,
    )
    .await?;
    Ok(GitCatalogVisibilityRead { index, format })
}

/// Read and validate a canonical v1 visibility proof.
pub async fn read(
    store: &Store,
    router: &StoreLayout<Store>,
    generation: u64,
    pack_index_hash: &str,
    git_validation_digest: &str,
) -> Result<GitVisibilityIndex> {
    read_with_format(
        store,
        router,
        generation,
        pack_index_hash,
        git_validation_digest,
    )
    .await
    .map(|read| read.index)
}

/// Read the canonical v1 proof applicable to one manifest.
pub async fn read_for_manifest(
    store: &Store,
    router: &StoreLayout<Store>,
    manifest: &Manifest,
) -> Result<Option<GitVisibilityRead>> {
    match read_with_format(
        store,
        router,
        manifest.generation,
        &manifest.pack_index_hash,
        &manifest.git_validation_digest,
    )
    .await
    {
        Ok(read) if read.index.matches_manifest(manifest) => Ok(Some(read)),
        Ok(read) => {
            let path = match read.format {
                GitVisibilityFormat::CatalogV1 => {
                    router.git_visibility_catalog_path(&manifest.git_validation_digest)
                }
                GitVisibilityFormat::DigestV1 => {
                    router.git_visibility_path(&manifest.git_validation_digest)
                }
            };
            Err(crate::error::MetadataError::CorruptObject {
                path: path.as_ref().to_owned(),
                reason: "digest-bound visibility proof does not match its manifest".to_owned(),
            })
        }
        Err(crate::error::MetadataError::Storage {
            source: StorageError::NotFound { .. },
        }) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Upload a visibility proof once and verify an existing immutable value.
pub async fn upload_if_absent(
    store: &Store,
    router: &StoreLayout<Store>,
    index: &GitVisibilityIndex,
) -> Result<()> {
    index.validate()?;
    #[cfg(feature = "remote-index")]
    {
        let session = crate::git_object_locator::GitObjectLocatorSession::open(
            Arc::clone(store.inner()),
            router.repo_prefix(),
        )
        .await?;
        let identity = session.catalog_identity();
        let catalog_matches = identity.is_some_and(|identity| {
            identity.generation == index.generation
                && identity.pack_index_hash.to_string() == index.pack_index_hash
        });
        if catalog_matches {
            let identity = identity.ok_or_else(|| {
                crate::error::MetadataError::Internal(
                    "matching Git object catalog identity disappeared".to_owned(),
                )
            })?;
            let catalog = session.all_object_ids_and_close().await?;
            let stored = GitVisibilityCatalogV1::from_index(index, &catalog, identity)?;
            let body = serde_json::to_vec(&stored).map_err(|error| {
                crate::error::MetadataError::Internal(format!(
                    "catalog visibility index serialize: {error}"
                ))
            })?;
            let path = router.git_visibility_catalog_path(&index.git_validation_digest);
            if body.len() as u64 > MAX_GIT_VISIBILITY_INDEX_BYTES {
                return Err(crate::error::MetadataError::CorruptObject {
                    path: path.as_ref().to_owned(),
                    reason: format!(
                        "visibility index exceeds {} bytes",
                        MAX_GIT_VISIBILITY_INDEX_BYTES
                    ),
                });
            }
            return upload_visibility_body(store, &path, Bytes::from(body)).await;
        }
        session.close().await?;
    }
    upload_digest_bound_if_absent(store, router, index).await
}

/// Upload a digest-bound visibility proof without opening the remote catalog.
///
/// This preserves the immutable digest-bound v1 contract for acknowledgement paths
/// that defer repository-wide catalog maintenance to the generation owner.
pub async fn upload_digest_bound_if_absent(
    store: &Store,
    router: &StoreLayout<Store>,
    index: &GitVisibilityIndex,
) -> Result<()> {
    index.validate()?;
    let stored = GitVisibilityDigestV1::from_index(index)?;
    let body = serde_json::to_vec(&stored).map_err(|error| {
        crate::error::MetadataError::Internal(format!("visibility index serialize: {error}"))
    })?;
    let path = router.git_visibility_path(&index.git_validation_digest);
    if body.len() as u64 > MAX_GIT_VISIBILITY_INDEX_BYTES {
        return Err(crate::error::MetadataError::CorruptObject {
            path: path.as_ref().to_owned(),
            reason: format!(
                "visibility index exceeds {} bytes",
                MAX_GIT_VISIBILITY_INDEX_BYTES
            ),
        });
    }
    upload_visibility_body(store, &path, Bytes::from(body)).await
}

/// Ensure a manifest's proof is bound to its exact published object catalog.
pub async fn ensure_catalog_bound(
    store: &Store,
    router: &StoreLayout<Store>,
    manifest: &Manifest,
) -> Result<bool> {
    #[cfg(feature = "remote-index")]
    {
        if catalog_bound_exists(store, router, manifest).await? {
            return Ok(true);
        }
        if let Some(index) = apply_catalog_journal_edits(store, router, manifest).await? {
            upload_catalog_index(store, router, &index).await?;
            return Ok(true);
        }
        let Some(read) = read_for_manifest(store, router, manifest).await? else {
            return Ok(false);
        };
        if read.format == GitVisibilityFormat::CatalogV1 {
            return Ok(true);
        }
        upload_if_absent(store, router, &read.index).await?;
        return Ok(read_for_manifest(store, router, manifest)
            .await?
            .is_some_and(|read| read.format == GitVisibilityFormat::CatalogV1));
    }
    #[cfg(not(feature = "remote-index"))]
    {
        let _ = (store, router, manifest);
        Ok(false)
    }
}

async fn upload_visibility_body(store: &Store, path: &ObjectPath, body: Bytes) -> Result<()> {
    match store.put(path, body.clone()).await {
        Ok(()) => Ok(()),
        Err(StorageError::StateConflict { .. }) => {
            let metadata = store.head(path).await?;
            if metadata.size > MAX_GIT_VISIBILITY_INDEX_BYTES {
                return Err(crate::error::MetadataError::CorruptObject {
                    path: path.as_ref().to_owned(),
                    reason: format!(
                        "existing visibility index is {} bytes; maximum is {}",
                        metadata.size, MAX_GIT_VISIBILITY_INDEX_BYTES
                    ),
                });
            }
            let (existing, _) = store
                .get_with_etag_bounded(path, MAX_GIT_VISIBILITY_INDEX_BYTES)
                .await?;
            if existing.len() as u64 > MAX_GIT_VISIBILITY_INDEX_BYTES {
                return Err(crate::error::MetadataError::CorruptObject {
                    path: path.as_ref().to_owned(),
                    reason: format!(
                        "existing visibility index exceeds {} bytes",
                        MAX_GIT_VISIBILITY_INDEX_BYTES
                    ),
                });
            }
            if existing == body {
                return Ok(());
            }
            Err(crate::error::MetadataError::CorruptObject {
                path: path.as_ref().to_owned(),
                reason: "immutable visibility index conflicts with the requested proof".to_owned(),
            })
        }
        Err(error) => Err(error.into()),
    }
}

/// Upload content-addressed ref-update visibility evidence.
pub async fn upload_edit(
    store: &Store,
    router: &StoreLayout<Store>,
    edit: &GitVisibilityEdit,
) -> Result<String> {
    edit.validate()?;
    let body = serde_json::to_vec(edit).map_err(|error| {
        crate::error::MetadataError::Internal(format!("visibility edit serialize: {error}"))
    })?;
    if body.len() as u64 > MAX_GIT_VISIBILITY_INDEX_BYTES {
        return Err(crate::error::MetadataError::CorruptObject {
            path: "git-visibility-edit".to_owned(),
            reason: format!(
                "visibility edit exceeds {} bytes",
                MAX_GIT_VISIBILITY_INDEX_BYTES
            ),
        });
    }
    let hash = blake3::hash(&body).to_hex().to_string();
    store
        .put(&router.git_visibility_edit_path(&hash), Bytes::from(body))
        .await?;
    Ok(hash)
}

/// Read and verify content-addressed ref-update visibility evidence.
pub async fn read_edit(
    store: &Store,
    router: &StoreLayout<Store>,
    evidence_hash: &str,
) -> Result<GitVisibilityEdit> {
    validate_hash(evidence_hash, "visibility edit hash")?;
    let path = router.git_visibility_edit_path(evidence_hash);
    let metadata = store.head(&path).await?;
    if metadata.size > MAX_GIT_VISIBILITY_INDEX_BYTES {
        return Err(crate::error::MetadataError::CorruptObject {
            path: path.as_ref().to_owned(),
            reason: format!(
                "visibility edit is {} bytes; maximum is {}",
                metadata.size, MAX_GIT_VISIBILITY_INDEX_BYTES
            ),
        });
    }
    let (body, _) = store
        .get_with_etag_bounded(&path, MAX_GIT_VISIBILITY_INDEX_BYTES)
        .await?;
    if blake3::hash(&body).to_hex().as_str() != evidence_hash {
        return Err(crate::error::MetadataError::CorruptObject {
            path: path.as_ref().to_owned(),
            reason: "visibility edit body does not match its identity".to_owned(),
        });
    }
    let edit: GitVisibilityEdit = serde_json::from_slice(&body).map_err(|error| {
        crate::error::MetadataError::CorruptObject {
            path: path.as_ref().to_owned(),
            reason: format!("invalid visibility edit JSON: {error}"),
        }
    })?;
    edit.validate()?;
    Ok(edit)
}

/// Stage a lazy ordinal proof for a ref-journal compaction.
///
/// A catalog-bound v1 proof can be carried forward without materializing its OID
/// dictionary. The pending object is immutable and keyed by the target
/// validation digest; the owner completes it after publishing the target
/// catalog, or the normal full rebuild remains available.
pub async fn prepare_catalog_journal_edits(
    store: &Store,
    router: &StoreLayout<Store>,
    base: &Manifest,
    edits: &[RefJournalEdit],
    final_refs: &BTreeMap<String, String>,
    generation: u64,
    pack_index_hash: &str,
    git_validation_digest: &str,
) -> Result<bool> {
    #[cfg(feature = "remote-index")]
    {
        if base.refs.is_empty() {
            return Ok(false);
        }
        let path = router.git_visibility_catalog_path(&base.git_validation_digest);
        let body = match read_bounded(store, &path).await {
            Ok(body) => body,
            Err(crate::error::MetadataError::Storage {
                source: StorageError::NotFound { .. },
            }) => return Ok(false),
            Err(error) => return Err(error),
        };
        let stored: GitVisibilityCatalogV1 = serde_json::from_slice(&body).map_err(|error| {
            crate::error::MetadataError::CorruptObject {
                path: path.as_ref().to_owned(),
                reason: format!("invalid catalog visibility index JSON: {error}"),
            }
        })?;
        let base_identity = stored.validate_binding(
            base.generation,
            &base.pack_index_hash,
            &base.git_validation_digest,
        )?;
        validate_hash(pack_index_hash, "pack index hash")?;
        validate_hash(git_validation_digest, "Git validation digest")?;
        let mut ref_tips = base.refs.clone();
        let edits = edits
            .iter()
            .map(|edit| {
                super::validate_ref_name(&edit.ref_name)?;
                if edit.old_oid.is_none() && edit.new_oid.is_none() {
                    return Err(super::corrupt(
                        "catalog visibility pending edit cannot omit both ref tips",
                    ));
                }
                if ref_tips.get(&edit.ref_name) != edit.old_oid.as_ref() {
                    return Err(super::corrupt(
                        "catalog visibility pending edit does not match its prior ref tip",
                    ));
                }
                if let Some(old_oid) = &edit.old_oid {
                    super::validate_oid(old_oid)?;
                }
                if let Some(new_oid) = &edit.new_oid {
                    super::validate_oid(new_oid)?;
                    let Some(evidence_hash) = edit.visibility_evidence_hash.as_deref() else {
                        return Ok(None);
                    };
                    validate_hash(evidence_hash, "visibility edit hash")?;
                } else if edit.visibility_evidence_hash.is_some() {
                    return Err(super::corrupt(
                        "deleted ref visibility edit cannot carry evidence",
                    ));
                }
                match &edit.new_oid {
                    Some(new_oid) => {
                        ref_tips.insert(edit.ref_name.clone(), new_oid.clone());
                    }
                    None => {
                        ref_tips.remove(&edit.ref_name);
                    }
                }
                Ok(Some(GitVisibilityPendingEdit {
                    ref_name: edit.ref_name.clone(),
                    old_oid: edit.old_oid.clone(),
                    new_oid: edit.new_oid.clone(),
                    visibility_evidence_hash: edit.visibility_evidence_hash.clone(),
                }))
            })
            .collect::<Result<Option<Vec<_>>>>()?;
        let Some(edits) = edits else {
            return Ok(false);
        };
        if ref_tips != *final_refs {
            return Err(super::corrupt(
                "catalog visibility pending edits do not match their target refs",
            ));
        }
        let pending = GitVisibilityPending {
            version: GIT_VISIBILITY_PENDING_VERSION,
            target_generation: generation,
            target_pack_index_hash: pack_index_hash.to_owned(),
            target_git_validation_digest: git_validation_digest.to_owned(),
            base_generation: base_identity.generation,
            base_pack_index_hash: base_identity.pack_index_hash.to_string(),
            base_git_validation_digest: base.git_validation_digest.clone(),
            base_catalog_digest: base_identity.catalog_digest.to_string(),
            base_object_count: base_identity.object_count,
            edits,
        };
        let body = serde_json::to_vec(&pending).map_err(|error| {
            crate::error::MetadataError::Internal(format!(
                "catalog visibility pending serialize: {error}"
            ))
        })?;
        if body.len() as u64 > MAX_GIT_VISIBILITY_INDEX_BYTES {
            return Err(crate::error::MetadataError::CorruptObject {
                path: router
                    .git_visibility_pending_path(git_validation_digest)
                    .as_ref()
                    .to_owned(),
                reason: format!(
                    "catalog visibility pending object exceeds {} bytes",
                    MAX_GIT_VISIBILITY_INDEX_BYTES
                ),
            });
        }
        store
            .put_exact(
                &router.git_visibility_pending_path(git_validation_digest),
                Bytes::from(body),
            )
            .await?;
        Ok(true)
    }
    #[cfg(not(feature = "remote-index"))]
    {
        let _ = (
            store,
            router,
            base,
            edits,
            final_refs,
            generation,
            pack_index_hash,
            git_validation_digest,
        );
        Ok(false)
    }
}

#[cfg(feature = "remote-index")]
async fn read_catalog_pending(
    store: &Store,
    router: &StoreLayout<Store>,
    manifest: &Manifest,
) -> Result<Option<GitVisibilityPending>> {
    validate_hash(&manifest.git_validation_digest, "Git validation digest")?;
    let pending_path = router.git_visibility_pending_path(&manifest.git_validation_digest);
    let body = match read_bounded(store, &pending_path).await {
        Ok(body) => body,
        Err(crate::error::MetadataError::Storage {
            source: StorageError::NotFound { .. },
        }) => return Ok(None),
        Err(error) => return Err(error),
    };
    let pending: GitVisibilityPending = serde_json::from_slice(&body).map_err(|error| {
        crate::error::MetadataError::CorruptObject {
            path: pending_path.as_ref().to_owned(),
            reason: format!("invalid catalog visibility pending JSON: {error}"),
        }
    })?;
    if pending.version != GIT_VISIBILITY_PENDING_VERSION
        || pending.target_generation != manifest.generation
        || pending.target_pack_index_hash != manifest.pack_index_hash
        || pending.target_git_validation_digest != manifest.git_validation_digest
    {
        return Err(super::corrupt(
            "catalog visibility pending object does not match its target manifest",
        ));
    }
    validate_hash(&pending.base_pack_index_hash, "base pack index hash")?;
    validate_hash(
        &pending.base_git_validation_digest,
        "base Git validation digest",
    )?;
    validate_hash(&pending.base_catalog_digest, "base catalog digest")?;
    Ok(Some(pending))
}

/// Check for a bounded pending visibility handoff bound to this manifest.
///
/// This is admission evidence, not a materialized proof. Fetch must still
/// validate the base catalog and edits while completing the handoff.
#[cfg(feature = "remote-index")]
pub async fn pending_bound_available(
    store: &Store,
    router: &StoreLayout<Store>,
    manifest: &Manifest,
) -> Result<bool> {
    Ok(read_catalog_pending(store, router, manifest)
        .await?
        .is_some())
}

#[cfg(feature = "remote-index")]
async fn apply_catalog_journal_edits(
    store: &Store,
    router: &StoreLayout<Store>,
    manifest: &Manifest,
) -> Result<Option<GitCatalogVisibilityIndex>> {
    let Some(pending) = read_catalog_pending(store, router, manifest).await? else {
        return Ok(None);
    };
    let base_path = router.git_visibility_catalog_path(&pending.base_git_validation_digest);
    let base_body = match read_bounded(store, &base_path).await {
        Ok(body) => body,
        Err(crate::error::MetadataError::Storage {
            source: StorageError::NotFound { .. },
        }) => return Ok(None),
        Err(error) => return Err(error),
    };
    let base_stored: GitVisibilityCatalogV1 =
        serde_json::from_slice(&base_body).map_err(|error| {
            crate::error::MetadataError::CorruptObject {
                path: base_path.as_ref().to_owned(),
                reason: format!("invalid base catalog visibility index JSON: {error}"),
            }
        })?;
    let base_identity = base_stored.validate_binding(
        pending.base_generation,
        &pending.base_pack_index_hash,
        &pending.base_git_validation_digest,
    )?;
    if base_identity.catalog_digest.to_string() != pending.base_catalog_digest
        || base_identity.object_count != pending.base_object_count
    {
        return Ok(None);
    }
    let base_session = match crate::git_object_locator::GitObjectLocatorSession::open_for_catalog(
        Arc::clone(store.inner()),
        router.repo_prefix(),
        base_identity,
        Duration::from_secs(60 * 60),
    )
    .await
    {
        Ok(session) => session,
        Err(crate::error::MetadataError::CorruptObject { .. }) => return Ok(None),
        Err(error) => return Err(error),
    };
    base_session.close().await?;
    let mut index = base_stored.into_catalog_index()?;
    let packs =
        crate::manifest_store::read_bulk_pack_list(store, router, &manifest.pack_index_hash)
            .await?;
    let inventory = packs
        .into_iter()
        .map(|pack| {
            let pack_id = MerkleHash::from_hex(&pack.pack_id).map_err(|error| {
                super::corrupt(format!(
                    "invalid manifest pack ID in catalog handoff: {error}"
                ))
            })?;
            Ok((
                pack_id,
                crate::git_object_locator::GitPackInventoryEntry {
                    pack_id,
                    object_count: pack.object_count,
                    pack_size: pack.size,
                },
            ))
        })
        .collect::<Result<HashMap<_, _>>>()?;
    let session = crate::git_object_locator::GitObjectLocatorSession::open(
        Arc::clone(store.inner()),
        router.repo_prefix(),
    )
    .await?;
    let result: Result<Option<GitCatalogVisibilityIndex>> = async {
        let Some(identity) = session.catalog_identity() else {
            return Ok(None);
        };
        if identity.generation != manifest.generation
            || identity.pack_index_hash.to_string() != manifest.pack_index_hash
            || identity.object_count < pending.base_object_count
            || !catalog_checkpoint_marker_matches(store, router, identity).await?
        {
            return Ok(None);
        }

        let mut required = HashMap::<[u8; 20], ()>::new();
        for oid in manifest.refs.values().chain(manifest.peeled_refs.values()) {
            required.insert(super::decode_oid(oid)?, ());
        }
        let mut base_refs = manifest.refs.clone();
        for edit in pending.edits.iter().rev() {
            match &edit.old_oid {
                Some(old_oid) => {
                    base_refs.insert(edit.ref_name.clone(), old_oid.clone());
                }
                None => {
                    base_refs.remove(&edit.ref_name);
                }
            }
        }
        let mut resolved = Vec::with_capacity(pending.edits.len());
        for pending_edit in pending.edits {
            super::validate_ref_name(&pending_edit.ref_name)?;
            let old_oid = pending_edit
                .old_oid
                .as_deref()
                .map(super::decode_oid)
                .transpose()?;
            // A deleted tip may occur in neither the target refs nor an
            // update delta. Resolve it explicitly so deletion can prove
            // membership in the old closure before removing that ref.
            if let Some(oid) = old_oid {
                required.insert(oid, ());
            }
            let new_oid = pending_edit
                .new_oid
                .as_deref()
                .map(super::decode_oid)
                .transpose()?;
            if let Some(new_oid) = new_oid {
                required.insert(new_oid, ());
                let Some(evidence_hash) = pending_edit.visibility_evidence_hash.as_deref() else {
                    return Err(super::corrupt(
                        "catalog visibility pending update is missing evidence",
                    ));
                };
                let evidence = read_edit(store, router, evidence_hash).await?;
                if evidence.new_oid
                    != pending_edit.new_oid.as_deref().ok_or_else(|| {
                        super::corrupt(
                            "catalog visibility pending update is missing its new ref tip",
                        )
                    })?
                {
                    return Err(super::corrupt(
                        "catalog visibility evidence does not match its pending ref edit",
                    ));
                }
                let base_ref_name = match (&pending_edit.old_oid, &evidence.old_oid) {
                    (expected, actual) if expected == actual => None,
                    (None, Some(base_oid)) => {
                        // Resolve against the prior ref map because the same
                        // journal may also move or delete the source ref.
                        base_refs
                            .iter()
                            .find(|(_, tip)| *tip == base_oid)
                            .map(|(name, _)| name.clone())
                    }
                    _ => {
                        return Err(super::corrupt(
                            "catalog visibility evidence does not match its pending ref edit",
                        ));
                    }
                };
                let source_oid = evidence
                    .old_oid
                    .as_deref()
                    .map(super::decode_oid)
                    .transpose()?;
                if let Some(oid) = source_oid {
                    required.insert(oid, ());
                }
                if evidence.old_oid != pending_edit.old_oid && base_ref_name.is_none() {
                    return Ok(None);
                }
                for oid in evidence.added.iter().chain(evidence.removed.iter()) {
                    required.insert(super::decode_oid(oid)?, ());
                }
                resolved.push(ResolvedGitVisibilityPendingEdit {
                    ref_name: pending_edit.ref_name,
                    old_oid,
                    source_oid,
                    new_oid: Some(new_oid),
                    base_ref_name,
                    evidence: Some(evidence),
                });
            } else {
                if pending_edit.visibility_evidence_hash.is_some() {
                    return Err(super::corrupt(
                        "deleted ref pending edit cannot carry visibility evidence",
                    ));
                }
                // Deleted tips need their own lookup: no surviving ref or
                // update evidence necessarily names the old object.
                if let Some(oid) = old_oid {
                    required.insert(oid, ());
                }
                resolved.push(ResolvedGitVisibilityPendingEdit {
                    ref_name: pending_edit.ref_name,
                    old_oid,
                    source_oid: old_oid,
                    new_oid: None,
                    base_ref_name: None,
                    evidence: None,
                });
            }
        }
        let mut object_ids = required.keys().copied().collect::<Vec<_>>();
        object_ids.sort_unstable();
        let lookups = session.lookup_batch(&object_ids, &inventory).await?;
        let mut ordinals = HashMap::with_capacity(object_ids.len());
        for (oid, lookup) in object_ids.into_iter().zip(lookups) {
            match lookup {
                crate::git_object_locator::GitObjectLookup::Hit(locator) => {
                    ordinals.insert(oid, locator.ordinal);
                }
                crate::git_object_locator::GitObjectLookup::Miss => return Ok(None),
                crate::git_object_locator::GitObjectLookup::Corrupt => {
                    return Err(super::corrupt(
                        "catalog visibility handoff encountered a corrupt locator row",
                    ));
                }
            }
        }
        index.rebind_identity(
            manifest.generation,
            &manifest.pack_index_hash,
            &manifest.git_validation_digest,
            &identity.catalog_digest.to_string(),
            identity.object_count,
        )?;
        for edit in resolved {
            let Some(evidence) = edit.evidence else {
                let old_oid = edit.old_oid.ok_or_else(|| {
                    super::corrupt("catalog visibility deletion has no old ref tip")
                })?;
                let old_ordinal = ordinals.get(&old_oid).copied().ok_or_else(|| {
                    super::corrupt("catalog visibility deletion old ref tip is absent")
                })?;
                if !index.contains_ordinal_in_ref(&edit.ref_name, old_ordinal) {
                    return Err(super::corrupt(
                        "catalog visibility deletion old ref tip is outside its prior closure",
                    ));
                }
                index.remove_ref(&edit.ref_name);
                continue;
            };
            let source_ordinal = edit
                .source_oid
                .map(|oid| {
                    ordinals.get(&oid).copied().ok_or_else(|| {
                        super::corrupt("catalog visibility source ref tip is absent")
                    })
                })
                .transpose()?;
            let new_ordinal =
                ordinals
                    .get(&edit.new_oid.ok_or_else(|| {
                        super::corrupt("catalog visibility new ref tip is absent")
                    })?)
                    .copied()
                    .ok_or_else(|| super::corrupt("catalog visibility new ref tip is absent"))?;
            let added = evidence
                .added
                .iter()
                .map(|oid| {
                    let oid = super::decode_oid(oid)?;
                    ordinals
                        .get(&oid)
                        .copied()
                        .ok_or_else(|| super::corrupt("catalog visibility added object is absent"))
                })
                .collect::<Result<Vec<_>>>()?;
            let removed = evidence
                .removed
                .iter()
                .map(|oid| {
                    let oid = super::decode_oid(oid)?;
                    ordinals.get(&oid).copied().ok_or_else(|| {
                        super::corrupt("catalog visibility removed object is absent")
                    })
                })
                .collect::<Result<Vec<_>>>()?;
            if let Some(base_ref_name) = edit.base_ref_name.as_deref()
                && !index.contains_ref(base_ref_name)
            {
                return Ok(None);
            }
            index.apply_ordinal_edit(
                edit.ref_name,
                &evidence,
                source_ordinal,
                new_ordinal,
                edit.base_ref_name.as_deref(),
                added,
                removed,
            )?;
        }
        if index.ref_count() != manifest.refs.len()
            || manifest.refs.keys().any(|name| !index.contains_ref(name))
        {
            return Err(super::corrupt(
                "catalog visibility handoff refs do not match its manifest",
            ));
        }
        for (name, oid) in manifest.refs.iter().chain(manifest.peeled_refs.iter()) {
            let oid = super::decode_oid(oid)?;
            let ordinal = ordinals
                .get(&oid)
                .copied()
                .ok_or_else(|| super::corrupt("catalog visibility manifest tip is absent"))?;
            if !index.contains_ordinal_in_ref(name, ordinal) {
                return Err(super::corrupt(
                    "catalog visibility handoff does not contain a manifest tip",
                ));
            }
        }
        index.validate()?;
        Ok(Some(index))
    }
    .await;
    let close = session.close().await;
    match (result, close) {
        (Ok(result), Ok(())) => Ok(result),
        (Err(error), Ok(())) | (Ok(_), Err(error)) => Err(error),
        (Err(error), Err(close_error)) => {
            tracing::warn!(
                error = %close_error,
                "Git catalog handoff reader close also failed after operation error"
            );
            Err(error)
        }
    }
}

#[cfg(feature = "remote-index")]
async fn upload_catalog_index(
    store: &Store,
    router: &StoreLayout<Store>,
    index: &GitCatalogVisibilityIndex,
) -> Result<()> {
    let stored = GitVisibilityCatalogV1::from_catalog_index(index)?;
    let body = serde_json::to_vec(&stored).map_err(|error| {
        crate::error::MetadataError::Internal(format!(
            "catalog visibility index serialize: {error}"
        ))
    })?;
    if body.len() as u64 > MAX_GIT_VISIBILITY_INDEX_BYTES {
        return Err(crate::error::MetadataError::CorruptObject {
            path: router
                .git_visibility_catalog_path(&index.git_validation_digest)
                .as_ref()
                .to_owned(),
            reason: format!(
                "visibility index exceeds {} bytes",
                MAX_GIT_VISIBILITY_INDEX_BYTES
            ),
        });
    }
    upload_visibility_body(
        store,
        &router.git_visibility_catalog_path(&index.git_validation_digest),
        Bytes::from(body),
    )
    .await
}

/// Build a generation proof by applying journal-owned immutable evidence.
///
/// Returns `None` when the base proof or any transaction evidence is absent,
/// so callers can retain the evidence-less repair path.
pub async fn compact_journal_edits(
    store: &Store,
    router: &StoreLayout<Store>,
    base: &Manifest,
    edits: &[RefJournalEdit],
    generation: u64,
    pack_index_hash: &str,
    git_validation_digest: &str,
    final_refs: &BTreeMap<String, String>,
) -> Result<Option<GitVisibilityIndex>> {
    let mut index = if base.refs.is_empty() {
        GitVisibilityIndex::new(
            base.generation,
            base.pack_index_hash.clone(),
            base.git_validation_digest.clone(),
            BTreeMap::new(),
        )?
    } else {
        match read_for_manifest(store, router, base).await? {
            Some(read) => read.index,
            None => return Ok(None),
        }
    };

    for edit in edits {
        match &edit.new_oid {
            None => {
                index.remove_ref(&edit.ref_name);
            }
            Some(new_oid) => {
                let Some(evidence_hash) = edit.visibility_evidence_hash.as_deref() else {
                    return Ok(None);
                };
                let evidence = read_edit(store, router, evidence_hash).await?;
                if evidence.new_oid != *new_oid {
                    return Err(crate::error::MetadataError::CorruptObject {
                        path: router
                            .git_visibility_edit_path(evidence_hash)
                            .as_ref()
                            .to_owned(),
                        reason: "visibility edit does not match its ref journal edit".to_owned(),
                    });
                }
                let base_ref = match (&edit.old_oid, &evidence.old_oid) {
                    (expected, actual) if expected == actual => None,
                    (None, Some(base_oid)) => {
                        // New-ref evidence may be a delta from an existing
                        // visible ref. An unbound local-only base stays on
                        // the owner's full repair path.
                        let Some(base_ref) = base
                            .refs
                            .iter()
                            .find(|(_, tip)| *tip == base_oid)
                            .map(|(name, _)| name.as_str())
                        else {
                            return Ok(None);
                        };
                        Some(base_ref)
                    }
                    _ => {
                        return Err(crate::error::MetadataError::CorruptObject {
                            path: router
                                .git_visibility_edit_path(evidence_hash)
                                .as_ref()
                                .to_owned(),
                            reason: "visibility edit does not match its ref journal edit"
                                .to_owned(),
                        });
                    }
                };
                match base_ref {
                    Some(base_ref) => index.apply_edit_with_base(
                        edit.ref_name.clone(),
                        &evidence,
                        Some(base_ref),
                    )?,
                    None => index.apply_edit(edit.ref_name.clone(), &evidence)?,
                }
            }
        }
    }

    if index.refs.keys().ne(final_refs.keys()) {
        return Err(crate::error::MetadataError::CorruptObject {
            path: "git-visibility-index".to_owned(),
            reason: "compacted visibility refs do not match the manifest".to_owned(),
        });
    }
    for (name, tip) in final_refs {
        let tip = super::decode_oid(tip)?;
        if !index.contains_in_ref(name, &tip) {
            return Err(crate::error::MetadataError::CorruptObject {
                path: "git-visibility-index".to_owned(),
                reason: format!("compacted visibility proof does not contain ref tip {name}"),
            });
        }
    }
    index.bind_identity(generation, pack_index_hash, git_validation_digest)?;
    Ok(Some(index))
}
