//! Bound the selection an owner can send for self-contained Git pack assembly.

use std::{
    collections::{HashMap, HashSet},
    time::Instant,
};

use crab_read::{FetchSelection, UploadPackFilter, upload_pack_wire::FetchRequest};
use crab_remote_git::VersionPair;
use gix_hash::ObjectId;
use uuid::Uuid;

use crate::metrics::PackClass;

// Bound the explicit list and the two SHA-1 names in each version pair.
const MAX_OBJECTS: usize = 16_384;
const MAX_ID_BYTES: usize = 512 * 1024;

#[derive(Clone, Copy)]
pub(super) enum Access {
    Owner { repository: Uuid, epoch: u64 },
    Scoped,
    Import,
    NoOwner,
}

impl Access {
    /// A candidate still needs a pinned, reopenable snapshot before dispatch.
    pub(super) fn classify(
        self,
        request: &FetchRequest,
        selection: &FetchSelection,
        overlay: bool,
    ) -> PackClass {
        let FetchSelection::Planned(plan) = selection else {
            return PackClass::Native;
        };
        match self {
            Self::Scoped => return PackClass::Scoped,
            Self::Import => return PackClass::Import,
            Self::NoOwner => return PackClass::NoOwner,
            Self::Owner { .. } => {}
        }
        if overlay {
            return PackClass::Overlay;
        }
        if !request.done {
            return PackClass::Negotiating;
        }
        if request.deepen.is_some()
            || request.deepen_since.is_some()
            || !request.deepen_not.is_empty()
            || request.deepen_relative
            || !request.shallow.is_empty()
            || !plan.shallow.is_empty()
            || !plan.unshallow.is_empty()
        {
            return PackClass::Shallow;
        }
        if request.filter != UploadPackFilter::None || plan.filter != UploadPackFilter::None {
            return PackClass::Filtered;
        }
        // Match the bases passed to generate_pack_with_bases. A fresh clone can
        // advertise thin-pack without giving the builder any external bases.
        if request.thin_pack && (!plan.common_haves.is_empty() || plan.completed.is_some()) {
            return PackClass::ExternalBases;
        }
        let objects = plan.object_ids.len();
        if objects == 0 {
            return PackClass::Empty;
        }
        if encoded_size(objects, plan.versions.len()).is_none() {
            return PackClass::Oversized;
        }
        PackClass::Candidate
    }
}

// Only the owner selects objects. Dispatch requires an independent worker
// capture and Cell proof to check this binding. Neither hash grants access.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(
    feature = "git-assembly-qualification",
    derive(serde::Serialize, serde::Deserialize),
    serde(deny_unknown_fields)
)]
pub(super) struct Binding {
    pub(super) repository: Uuid,
    pub(super) placement: u64,
    pub(super) epoch: u64,
    pub(super) capture: [u8; 32],
}

impl Binding {
    fn digest(self) -> blake3::Hash {
        let mut hash = blake3::Hasher::new_derive_key("crab owner-selected full Git pack v1");
        hash.update(self.repository.as_bytes());
        hash.update(&self.placement.to_be_bytes());
        hash.update(&self.epoch.to_be_bytes());
        hash.update(&self.capture);
        hash.finalize()
    }
}

// Version 1 has one mode: unrestricted repository visibility (excluding
// internal refs), explicit SHA-1 objects, no shallow boundary or thin bases.
// The header carries the version, capture binding and two big-endian counts.
const FORMAT: &[u8; 4] = b"CGP\x01";
const HEADER: usize = 4 + 32 + 2 + 2;

pub(super) struct Selection {
    pub(super) objects: Vec<ObjectId>,
    pub(super) versions: Vec<VersionPair>,
}

#[derive(Clone)]
pub(super) struct Prepared {
    pub(super) bytes: usize,
    #[cfg(feature = "git-assembly-qualification")]
    pub(super) binding: Binding,
    #[cfg(feature = "git-assembly-qualification")]
    wire: bytes::Bytes,
}

#[cfg(feature = "git-assembly-qualification")]
impl Prepared {
    /// Recheck the worker's inputs before opening any storage.
    pub(super) fn into_wire(
        self,
        access: Access,
        placement: u64,
        capture: Option<[u8; 32]>,
    ) -> Option<(Binding, bytes::Bytes)> {
        let Access::Owner { repository, epoch } = access else {
            return None;
        };
        let actual = Binding {
            repository,
            placement,
            epoch,
            capture: capture?,
        };
        (self.binding == actual).then_some((actual, self.wire))
    }
}

impl Selection {
    fn encode(&self, binding: Binding) -> Option<Vec<u8>> {
        let n = self.objects.len();
        let pairs = self.versions.len();
        let size = encoded_size(n, pairs)?;
        let mut bytes = Vec::with_capacity(size);
        bytes.extend_from_slice(FORMAT);
        bytes.extend_from_slice(binding.digest().as_bytes());
        bytes.extend_from_slice(&u16::try_from(n).ok()?.to_be_bytes());
        bytes.extend_from_slice(&u16::try_from(pairs).ok()?.to_be_bytes());
        let mut positions = HashMap::with_capacity(n);
        for (index, oid) in self.objects.iter().enumerate() {
            let index = u16::try_from(index).ok()?;
            if oid.is_null()
                || oid.as_bytes().len() != 20
                || positions.insert(*oid, index).is_some()
            {
                return None;
            }
            bytes.extend_from_slice(oid.as_bytes());
        }
        // The planner may name versions outside this response. Indices
        // prevent a hint from expanding the worker's authorized read set.
        for pair in &self.versions {
            if pair.newer == pair.older {
                return None;
            }
            bytes.extend_from_slice(&positions.get(&pair.newer)?.to_be_bytes());
            bytes.extend_from_slice(&positions.get(&pair.older)?.to_be_bytes());
        }
        Some(bytes)
    }

    fn decode(bytes: &[u8], expected: blake3::Hash, binding: Binding) -> Option<Self> {
        if bytes.len() > MAX_ID_BYTES || blake3::hash(bytes) != expected {
            return None;
        }
        Self::from_verified(bytes, binding)
    }

    // The worker authenticates the whole frame, including these bytes, before decoding.
    pub(super) fn from_verified(bytes: &[u8], binding: Binding) -> Option<Self> {
        if !(HEADER..=MAX_ID_BYTES).contains(&bytes.len())
            || bytes.get(..4)? != FORMAT
            || bytes.get(4..36)? != binding.digest().as_bytes()
        {
            return None;
        }
        let index = |bytes: &[u8]| Some(usize::from(u16::from_be_bytes(bytes.try_into().ok()?)));
        let n = index(bytes.get(36..38)?)?;
        let pairs = index(bytes.get(38..HEADER)?)?;
        if encoded_size(n, pairs)? != bytes.len() {
            return None;
        }
        let (ids, hints) = bytes[HEADER..].split_at(n * 20);
        let mut unique = HashSet::with_capacity(n);
        let mut objects = Vec::with_capacity(n);
        for raw in ids.as_chunks::<20>().0 {
            let oid = ObjectId::try_from(raw.as_slice()).ok()?;
            if oid.is_null() || !unique.insert(oid) {
                return None;
            }
            objects.push(oid);
        }
        let mut versions = Vec::with_capacity(pairs);
        for pair in hints.as_chunks::<4>().0 {
            let newer = *objects.get(index(&pair[..2])?)?;
            let older = *objects.get(index(&pair[2..])?)?;
            if newer == older {
                return None;
            }
            versions.push(VersionPair { newer, older });
        }
        Some(Self { objects, versions })
    }
}

fn encoded_size(objects: usize, pairs: usize) -> Option<usize> {
    if !(1..=MAX_OBJECTS).contains(&objects) || pairs > (MAX_ID_BYTES / 20 - objects) / 2 {
        return None;
    }
    let bytes = HEADER + objects * 20 + pairs * 4;
    (bytes <= MAX_ID_BYTES).then_some(bytes)
}

impl Access {
    /// Return only a bounded selection that exactly matches the owner's plan.
    pub(super) async fn preflight(
        self,
        selection: &FetchSelection,
        placement: u64,
        capture: Option<[u8; 32]>,
        forwarded: bool,
    ) -> Option<Prepared> {
        let (Self::Owner { repository, epoch }, FetchSelection::Planned(plan)) = (self, selection)
        else {
            return None;
        };
        let start = Instant::now();
        let result = if let Some(capture) = capture {
            let binding = Binding {
                repository,
                placement,
                epoch,
                capture,
            };
            let input = Selection {
                objects: plan.object_ids.clone(),
                versions: plan.versions.clone(),
            };
            tokio::task::spawn_blocking(move || {
                let bytes = input.encode(binding).ok_or("selection")?;
                let expected = blake3::hash(&bytes);
                let decoded = Selection::decode(&bytes, expected, binding).ok_or("mismatch")?;
                if decoded.objects != input.objects || decoded.versions != input.versions {
                    return Err("mismatch");
                }
                Ok(Prepared {
                    bytes: bytes.len(),
                    #[cfg(feature = "git-assembly-qualification")]
                    binding,
                    #[cfg(feature = "git-assembly-qualification")]
                    wire: bytes.into(),
                })
            })
            .await
            .unwrap_or(Err("task"))
        } else {
            Err("capture")
        };
        let outcome = result.as_ref().err().copied().unwrap_or("encoded");
        tracing::debug!(target: "crab_server::git::assembly",
            forwarded, outcome, elapsed_us = start.elapsed().as_micros(), "Git selection preflight");
        result.ok()
    }
}

#[cfg(test)]
#[path = "assembly_tests.rs"]
mod tests;
