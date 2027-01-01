//! Private, bounded inputs to an assembly attempt. The expected digest must
//! come from the issuer independently of the bytes. It grants no access.

use bytes::Bytes;
use crab_coordination::read_retention::ReadRetentionRevision;
use crab_metadata::capsule_protocol::{CapsuleRefHead, RootSnapshot};
use crab_read::{
    ReadError,
    capsule_protocol::{CapsuleRepositoryView, open_git_view_from_committed_frontier},
};
use crab_storage::ETag;
use serde::{Deserialize, Serialize};

use super::{
    GitError,
    assembly::{Binding, Selection},
};
use crate::{
    cells::application::OwnerProof,
    repository::{GIT_VIEW_LIMITS, Repository},
};

pub(super) const MAX_HEADS: usize = 256;
const MAX_BODY: usize = 2 << 20;
const MAX_HEADER: usize = 16 << 10;
pub(super) const MAX_FRAME: usize = 8 + MAX_HEADER + MAX_BODY;
const MAGIC: &[u8; 4] = b"CGS\x01";

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Claim {
    pub(super) owner: String,
    pub(super) revision: ReadRetentionRevision,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Header {
    pub(super) binding: Binding,
    pub(super) issuer: OwnerProof,
    pub(super) catalog_epoch: u32,
    pub(super) claim: Claim,
    // Each reuse is a new authenticated offer, even for equal selections
    // within one clock tick. It can never consume the old provider revision.
    pub(super) reuse: Option<uuid::Uuid>,
    e_tag: Option<String>,
    version: Option<String>,
    heads: usize,
    inventory: [u8; 32],
}

// Compare physical sources as well as logical tips. Repacking may preserve
// every visible ref while replacing the entire inventory covered by the claim.
fn inventory(view: &CapsuleRepositoryView) -> [u8; 32] {
    let mut hash = blake3::Hasher::new_derive_key("crab assembly retained sources v1");
    hash.update(view.state_digest().as_bytes());
    for pointer in view.capsule_run_pointers() {
        hash.update(pointer.hash().as_bytes());
    }
    *hash.finalize().as_bytes()
}

pub(super) struct Sources {
    body: Vec<u8>,
    heads: usize,
    inventory: [u8; 32],
    tag: ETag,
}

impl Sources {
    pub(super) fn encode(
        view: &CapsuleRepositoryView,
        selection: &[u8],
    ) -> Result<Option<Self>, GitError> {
        let Some(heads) = view.git_committed_heads() else {
            return Ok(None);
        };
        let count = heads.len();
        if count > MAX_HEADS {
            return Ok(None);
        }
        let mut body = Vec::new();
        // Length-prefix the binary root and each canonical head. The remaining
        // bytes are exactly one selection with its own checked length.
        let mut append = |field: &[u8]| {
            if body.len() + 4 + field.len() + selection.len() > MAX_BODY {
                return false;
            }
            body.extend_from_slice(&(field.len() as u32).to_be_bytes());
            body.extend_from_slice(field);
            true
        };
        if !append(view.root().bytes()) {
            return Ok(None);
        }
        for head in heads {
            if !append(&head?.encode().map_err(ReadError::from)?) {
                return Ok(None);
            }
        }
        body.extend_from_slice(selection);
        Ok(Some(Self {
            body,
            heads: count,
            inventory: inventory(view),
            tag: view.root_snapshot().etag().clone(),
        }))
    }

    pub(super) fn seal(
        self,
        binding: Binding,
        issuer: OwnerProof,
        catalog_epoch: u32,
        claim: Claim,
        reuse: Option<uuid::Uuid>,
    ) -> Result<Frame, GitError> {
        let header = Header {
            binding,
            issuer,
            catalog_epoch,
            claim,
            reuse,
            e_tag: self.tag.e_tag,
            version: self.tag.version,
            heads: self.heads,
            inventory: self.inventory,
        };
        let header = serde_json::to_vec(&header).map_err(crate::Error::from)?;
        if header.len() > MAX_HEADER {
            return Err(GitError::Busy);
        }
        let mut bytes = Vec::with_capacity(8 + header.len() + self.body.len());
        bytes.extend_from_slice(MAGIC);
        bytes.extend_from_slice(&(header.len() as u32).to_be_bytes());
        bytes.extend_from_slice(&header);
        bytes.extend_from_slice(&self.body);
        Ok(Frame {
            expected: blake3::hash(&bytes),
            bytes,
        })
    }
}

#[derive(Clone)]
pub(super) struct Frame {
    pub(super) expected: blake3::Hash,
    pub(super) bytes: Vec<u8>,
}

fn field<'a>(input: &mut &'a [u8], max: usize) -> Result<&'a [u8], GitError> {
    let (len, rest) = input.split_at_checked(4).ok_or(GitError::Busy)?;
    let len = u32::from_be_bytes(len.try_into().map_err(|_| GitError::Busy)?) as usize;
    if len > max {
        return Err(GitError::Busy);
    }
    let (value, rest) = rest.split_at_checked(len).ok_or(GitError::Busy)?;
    *input = rest;
    Ok(value)
}

pub(super) struct Snapshot {
    pub(super) header: Header,
    pub(super) selection: Selection,
    pub(super) sources: blake3::Hash,
    root: RootSnapshot,
    heads: Vec<CapsuleRefHead>,
}

impl Frame {
    pub(super) fn decode(self) -> Result<Snapshot, GitError> {
        if self.bytes.len() > MAX_FRAME || blake3::hash(&self.bytes) != self.expected {
            return Err(GitError::Busy);
        }
        let mut body = self.bytes.strip_prefix(MAGIC).ok_or(GitError::Busy)?;
        let encoded = field(&mut body, MAX_HEADER)?;
        let header: Header = serde_json::from_slice(encoded).map_err(crate::Error::from)?;
        // Nested Cell proofs also travel in other protocols. Require their exact
        // encoding here so an older worker cannot silently ignore added fields.
        if serde_json::to_vec(&header).map_err(crate::Error::from)? != encoded
            || body.len() > MAX_BODY
            || header.heads > MAX_HEADS
            || header.issuer.epoch != header.binding.epoch
            || blake3::Hash::from_hex(&header.claim.owner).is_err()
        {
            return Err(GitError::Busy);
        }
        let sources = body;
        let tag = ETag {
            e_tag: header.e_tag.clone(),
            version: header.version.clone(),
        };
        let root = RootSnapshot::from_provider_observation(
            Bytes::copy_from_slice(field(&mut body, MAX_BODY)?),
            tag,
        )
        .map_err(ReadError::from)?;
        if root.record().root().gc_fence().is_some() {
            return Err(GitError::Busy);
        }
        let mut heads = Vec::with_capacity(header.heads);
        for _ in 0..header.heads {
            let head =
                CapsuleRefHead::decode(field(&mut body, MAX_BODY)?).map_err(ReadError::from)?;
            if head.direct_grant().is_some() || head.prepared_activation_id().is_some() {
                return Err(GitError::Busy);
            }
            heads.push(head);
        }
        let selection = Selection::from_verified(body, header.binding).ok_or(GitError::Busy)?;
        Ok(Snapshot {
            header,
            selection,
            // Compare the exact encoded root and heads before reading a retained
            // run. Only the selected objects may change between these offers.
            sources: blake3::hash(&sources[..sources.len() - body.len()]),
            root,
            heads,
        })
    }
}

impl Snapshot {
    pub(super) async fn reopen(
        &self,
        entry: &Repository,
    ) -> Result<CapsuleRepositoryView, GitError> {
        let view = open_git_view_from_committed_frontier(
            &entry.layout,
            self.root.clone(),
            &self.heads,
            GIT_VIEW_LIMITS,
        )
        .await?;
        if inventory(&view) != self.header.inventory {
            return Err(GitError::Busy);
        }
        Ok(view)
    }
}
