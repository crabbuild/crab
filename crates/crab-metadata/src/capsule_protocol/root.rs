use std::collections::{BTreeMap, BTreeSet};

use bytes::Bytes;
use serde::{Deserialize, Serialize};

use crate::error::{MetadataError, Result};
use crate::validation::{validate_content_hash, validate_sha1};

use super::{HistorySegmentPointer, valid_ref_name, valid_ref_namespace};

const ROOT_MAGIC: &[u8; 8] = b"CRBROOT1";
const ROOT_VERSION: u32 = 2;
const ROOT_HEADER_BYTES: usize = ROOT_MAGIC.len() + 4 + 8;
const ROOT_DIGEST_BYTES: usize = 32;
/// Maximum encoded repository-root size accepted by readers and writers.
pub const MAX_ROOT_BYTES: u64 = 8 * 1024 * 1024;
/// Maximum post-checkpoint capsules kept in one repository root.
pub const MAX_CAPSULE_FRONTIER: usize = 8;
/// Maximum ref transactions admitted before a complete checkpoint is required.
pub const MAX_DELTA_DEPTH: u32 = 500;

/// Root fence that excludes publications during one GC sweep.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GcFence {
    id: String,
    expires_at_unix: u64,
}

impl GcFence {
    /// Create one bounded maintenance-fence identity.
    pub fn new(id: impl Into<String>, expires_at_unix: u64) -> Result<Self> {
        let fence = Self {
            id: id.into(),
            expires_at_unix,
        };
        validate_gc_fence(&fence)?;
        Ok(fence)
    }

    /// Return the content-hash-shaped owner identity.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Return the wall-clock deadline used to diagnose a stranded fence.
    ///
    /// Expiry never transfers ownership: only the exact fence owner may clear
    /// it, because a paused sweeper could otherwise race a new publication.
    #[must_use]
    pub fn expires_at_unix(&self) -> u64 {
        self.expires_at_unix
    }
}

/// Root reference to one durable immutable capsule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CapsulePointer {
    hash: String,
    size: u64,
    level: u8,
    capsule_count: u32,
    transaction_ids: Vec<String>,
    newest_base_root_digest: String,
    control_offset: u64,
    control_size: u64,
    footer_hash: String,
}

impl CapsulePointer {
    /// Create a root pointer with the run control suffix carried inline.
    pub fn new(
        hash: impl Into<String>,
        size: u64,
        control_offset: u64,
        control_size: u64,
        footer_hash: impl Into<String>,
        level: u8,
        transaction_ids: Vec<String>,
        newest_base_root_digest: impl Into<String>,
    ) -> Result<Self> {
        let capsule_count = u32::try_from(transaction_ids.len())
            .map_err(|_| contract_error("root capsule run count cannot be represented"))?;
        let pointer = Self {
            hash: hash.into(),
            size,
            level,
            capsule_count,
            transaction_ids,
            newest_base_root_digest: newest_base_root_digest.into(),
            control_offset,
            control_size,
            footer_hash: footer_hash.into(),
        };
        validate_capsule_pointer(&pointer)?;
        Ok(pointer)
    }

    /// Return the capsule's BLAKE3 object identity.
    #[must_use]
    pub fn hash(&self) -> &str {
        &self.hash
    }

    /// Return the complete capsule size.
    #[must_use]
    pub fn size(&self) -> u64 {
        self.size
    }

    /// Return the size class `ceil(log2(capsule_count))`; singleton runs use zero.
    #[must_use]
    pub fn level(&self) -> u8 {
        self.level
    }

    /// Return the number of complete capsules in this run.
    #[must_use]
    pub fn capsule_count(&self) -> u32 {
        self.capsule_count
    }

    /// Return transaction identities in publication order.
    #[must_use]
    pub fn transaction_ids(&self) -> &[String] {
        &self.transaction_ids
    }

    /// Return the parent root digest extended by the newest capsule.
    #[must_use]
    pub fn newest_base_root_digest(&self) -> &str {
        &self.newest_base_root_digest
    }

    /// Return the absolute offset of the authenticated run control suffix.
    #[must_use]
    pub const fn control_offset(&self) -> u64 {
        self.control_offset
    }

    /// Return the size of the authenticated run control suffix.
    #[must_use]
    pub const fn control_size(&self) -> u64 {
        self.control_size
    }

    /// Return the BLAKE3 identity of the authenticated run footer.
    #[must_use]
    pub fn footer_hash(&self) -> &str {
        &self.footer_hash
    }
}

/// Root reference to one complete immutable repository checkpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckpointPointer {
    pub(super) format: u32,
    hash: String,
    size: u64,
    control_offset: u64,
    control_size: u64,
    footer_hash: String,
    covered_generation: u64,
    covered_root_digest: String,
    pack_count: u32,
    object_count: u64,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "super::ref_head::cache::RefHeadCachePointer::deserialize_optional"
    )]
    pub(super) ref_heads: Option<super::ref_head::cache::RefHeadCachePointer>,
}

impl CheckpointPointer {
    /// Create a metadata-only layered-checkpoint pointer.
    #[expect(
        clippy::too_many_arguments,
        reason = "the serialized pointer carries each independently authenticated checkpoint field"
    )]
    pub fn new_layered(
        hash: impl Into<String>,
        size: u64,
        control_offset: u64,
        control_size: u64,
        footer_hash: impl Into<String>,
        covered_generation: u64,
        covered_root_digest: impl Into<String>,
        pack_count: u32,
        object_count: u64,
    ) -> Result<Self> {
        let pointer = Self {
            format: super::layered::CHECKPOINT_VERSION,
            hash: hash.into(),
            size,
            control_offset,
            control_size,
            footer_hash: footer_hash.into(),
            covered_generation,
            covered_root_digest: covered_root_digest.into(),
            pack_count,
            object_count,
            ref_heads: None,
        };
        validate_checkpoint_pointer(&pointer)?;
        Ok(pointer)
    }

    /// Return the authenticated checkpoint wire format version.
    #[must_use]
    pub const fn format(&self) -> u32 {
        self.format
    }

    /// Return the immutable checkpoint object identity.
    #[must_use]
    pub fn hash(&self) -> &str {
        &self.hash
    }

    /// Return the complete checkpoint object size.
    #[must_use]
    pub fn size(&self) -> u64 {
        self.size
    }

    /// Return the byte offset at which the authenticated checkpoint control suffix begins.
    #[must_use]
    pub fn control_offset(&self) -> u64 {
        self.control_offset
    }

    /// Return the authenticated checkpoint control suffix length.
    #[must_use]
    pub fn control_size(&self) -> u64 {
        self.control_size
    }

    /// Return the BLAKE3 hash of the checkpoint footer.
    #[must_use]
    pub fn footer_hash(&self) -> &str {
        &self.footer_hash
    }

    /// Return the repository generation materialized by this checkpoint.
    #[must_use]
    pub fn covered_generation(&self) -> u64 {
        self.covered_generation
    }

    /// Return the authenticated root materialized by this checkpoint.
    #[must_use]
    pub fn covered_root_digest(&self) -> &str {
        &self.covered_root_digest
    }

    /// Return the number of independently usable Git packs.
    #[must_use]
    pub fn pack_count(&self) -> u32 {
        self.pack_count
    }

    /// Return the number of Git objects in the complete checkpoint pack.
    #[must_use]
    pub fn object_count(&self) -> u64 {
        self.object_count
    }
}

/// Complete mutable authority for one capsule-protocol repository generation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepositoryRoot {
    version: u32,
    repository_id: String,
    ref_epoch: String,
    generation: u64,
    parent_root_digest: Option<String>,
    latest_transaction_base_digest: Option<String>,
    refs: BTreeMap<String, String>,
    peeled_refs: BTreeMap<String, String>,
    head: String,
    checkpoint: Option<CheckpointPointer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    history: Option<HistorySegmentPointer>,
    capsule_frontier: Vec<CapsulePointer>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    compacted_ref_transactions: BTreeMap<String, String>,
    delta_depth: u32,
    gc_fence: Option<GcFence>,
    capabilities: BTreeSet<String>,
}

impl RepositoryRoot {
    /// Create an unborn generation-zero repository root.
    pub fn initial(repository_id: &str, head: &str) -> Result<Self> {
        let root = Self {
            version: ROOT_VERSION,
            repository_id: repository_id.to_owned(),
            ref_epoch: repository_id.to_owned(),
            generation: 0,
            parent_root_digest: None,
            latest_transaction_base_digest: None,
            refs: BTreeMap::new(),
            peeled_refs: BTreeMap::new(),
            head: head.to_owned(),
            checkpoint: None,
            history: None,
            capsule_frontier: Vec::new(),
            compacted_ref_transactions: BTreeMap::new(),
            delta_depth: 0,
            gc_fence: None,
            capabilities: BTreeSet::new(),
        };
        validate_root(&root)?;
        Ok(root)
    }

    /// Return whether every authority field still describes an unmodified origin.
    ///
    /// The caller must separately bind repository identity, HEAD and the complete
    /// control inventory; empty current refs alone cannot prove publication absence.
    #[must_use]
    pub fn is_pristine_origin(&self) -> bool {
        matches!(self.version, 1 | 2)
            && self.ref_epoch == self.repository_id
            && self.generation == 0
            && self.parent_root_digest.is_none()
            && self.latest_transaction_base_digest.is_none()
            && self.refs.is_empty()
            && self.peeled_refs.is_empty()
            && self.checkpoint.is_none()
            && self.history.is_none()
            && self.capsule_frontier.is_empty()
            && self.compacted_ref_transactions.is_empty()
            && self.delta_depth == 0
            && self.gc_fence.is_none()
            && self.capabilities.is_empty()
            && validate_root(self).is_ok()
    }

    /// Build the next generation after applying one already validated transaction.
    pub fn advance(
        &self,
        parent_root_digest: &str,
        refs: BTreeMap<String, String>,
        peeled_refs: BTreeMap<String, String>,
        capsule_frontier: Vec<CapsulePointer>,
        transaction_id: &str,
    ) -> Result<Self> {
        self.require_current_format()?;
        if self.gc_fence.is_some() {
            return Err(contract_error(
                "ref publication is forbidden while the GC fence is active",
            ));
        }
        validate_content_hash(
            transaction_id,
            "new root transaction id",
            "capsule-protocol root",
        )?;
        if capsule_frontier
            .last()
            .is_none_or(|run| run.newest_base_root_digest != parent_root_digest)
        {
            return Err(contract_error(
                "newest capsule run does not extend the parent root",
            ));
        }
        let retained = self
            .capsule_frontier
            .iter()
            .flat_map(|run| run.transaction_ids.iter())
            .cloned()
            .collect::<BTreeSet<_>>();
        let next = capsule_frontier
            .iter()
            .flat_map(|run| run.transaction_ids.iter())
            .cloned()
            .collect::<BTreeSet<_>>();
        if retained.contains(transaction_id)
            || !next.contains(transaction_id)
            || !retained.is_subset(&next)
            || next.len() != retained.len() + 1
        {
            return Err(contract_error(
                "new capsule frontier must retain every transaction and add exactly one",
            ));
        }
        let root = Self {
            version: ROOT_VERSION,
            repository_id: self.repository_id.clone(),
            ref_epoch: self.ref_epoch.clone(),
            generation: self
                .generation
                .checked_add(1)
                .ok_or_else(|| contract_error("root generation overflowed"))?,
            parent_root_digest: Some(parent_root_digest.to_owned()),
            latest_transaction_base_digest: Some(parent_root_digest.to_owned()),
            refs,
            peeled_refs,
            head: self.head.clone(),
            checkpoint: self.checkpoint.clone(),
            history: self.history.clone(),
            capsule_frontier,
            compacted_ref_transactions: self.compacted_ref_transactions.clone(),
            delta_depth: self
                .delta_depth
                .checked_add(1)
                .ok_or_else(|| contract_error("root delta depth overflowed"))?,
            gc_fence: None,
            capabilities: self.capabilities.clone(),
        };
        validate_root(&root)?;
        Ok(root)
    }

    /// Publish a checkpoint for this exact root and reset the bounded delta frontier.
    pub fn install_checkpoint(
        &self,
        parent_root_digest: &str,
        checkpoint: CheckpointPointer,
        history: Option<HistorySegmentPointer>,
    ) -> Result<Self> {
        self.require_current_format()?;
        if self.gc_fence.is_some() {
            return Err(contract_error(
                "checkpoint publication is forbidden while the GC fence is active",
            ));
        }
        if checkpoint.covered_generation != self.generation
            || checkpoint.covered_root_digest != parent_root_digest
        {
            return Err(contract_error(
                "checkpoint does not cover the exact parent root generation",
            ));
        }
        self.validate_history_successor(
            parent_root_digest,
            history.as_ref(),
            !self.capsule_frontier.is_empty(),
        )?;
        let root = Self {
            version: ROOT_VERSION,
            repository_id: self.repository_id.clone(),
            ref_epoch: self.ref_epoch.clone(),
            generation: self.generation,
            parent_root_digest: Some(parent_root_digest.to_owned()),
            latest_transaction_base_digest: None,
            refs: self.refs.clone(),
            peeled_refs: self.peeled_refs.clone(),
            head: self.head.clone(),
            checkpoint: Some(checkpoint),
            history,
            capsule_frontier: Vec::new(),
            compacted_ref_transactions: self.compacted_ref_transactions.clone(),
            delta_depth: 0,
            gc_fence: None,
            capabilities: self.capabilities.clone(),
        };
        validate_root(&root)?;
        Ok(root)
    }

    /// Install a checkpoint that folds the exact visible per-ref head positions.
    pub fn install_ref_checkpoint(
        &self,
        parent_root_digest: &str,
        checkpoint: CheckpointPointer,
        history: HistorySegmentPointer,
        refs: BTreeMap<String, String>,
        peeled_refs: BTreeMap<String, String>,
        compacted_ref_transactions: BTreeMap<String, String>,
    ) -> Result<Self> {
        self.require_current_format()?;
        if self.gc_fence.is_some() {
            return Err(contract_error(
                "checkpoint publication is forbidden while the GC fence is active",
            ));
        }
        if checkpoint.covered_generation != self.generation
            || checkpoint.covered_root_digest != parent_root_digest
        {
            return Err(contract_error(
                "checkpoint does not cover the exact parent root generation",
            ));
        }
        self.validate_history_successor(parent_root_digest, Some(&history), true)?;
        let root = Self {
            version: ROOT_VERSION,
            repository_id: self.repository_id.clone(),
            ref_epoch: self.ref_epoch.clone(),
            generation: self
                .generation
                .checked_add(1)
                .ok_or_else(|| contract_error("root generation overflowed"))?,
            parent_root_digest: Some(parent_root_digest.to_owned()),
            latest_transaction_base_digest: None,
            refs,
            peeled_refs,
            head: self.head.clone(),
            checkpoint: Some(checkpoint),
            history: Some(history),
            capsule_frontier: Vec::new(),
            compacted_ref_transactions,
            delta_depth: 0,
            gc_fence: None,
            capabilities: self.capabilities.clone(),
        };
        validate_root(&root)?;
        Ok(root)
    }

    /// Retarget HEAD while preserving the complete published repository state.
    pub fn retarget_head(
        &self,
        parent_root_digest: &str,
        expected_head: &str,
        head: &str,
    ) -> Result<Self> {
        self.require_current_format()?;
        if self.gc_fence.is_some() {
            return Err(contract_error(
                "HEAD publication is forbidden while the GC fence is active",
            ));
        }
        if self.head != expected_head {
            return Err(contract_error("root HEAD changed from its expected value"));
        }
        let mut root = self.clone();
        root.parent_root_digest = Some(parent_root_digest.to_owned());
        root.head = head.to_owned();
        validate_root(&root)?;
        Ok(root)
    }

    /// Install an exclusive GC fence without changing logical repository state.
    pub fn begin_gc(&self, parent_root_digest: &str, fence: GcFence) -> Result<Self> {
        self.require_current_format()?;
        if self.gc_fence.is_some() {
            return Err(contract_error(
                "GC fencing requires an unfenced repository root",
            ));
        }
        let root = Self {
            version: ROOT_VERSION,
            repository_id: self.repository_id.clone(),
            ref_epoch: self.ref_epoch.clone(),
            generation: self.generation,
            parent_root_digest: Some(parent_root_digest.to_owned()),
            latest_transaction_base_digest: self.latest_transaction_base_digest.clone(),
            refs: self.refs.clone(),
            peeled_refs: self.peeled_refs.clone(),
            head: self.head.clone(),
            checkpoint: self.checkpoint.clone(),
            history: self.history.clone(),
            capsule_frontier: self.capsule_frontier.clone(),
            compacted_ref_transactions: self.compacted_ref_transactions.clone(),
            delta_depth: self.delta_depth,
            gc_fence: Some(fence),
            capabilities: self.capabilities.clone(),
        };
        validate_root(&root)?;
        Ok(root)
    }

    /// Fence restore work and atomically retire every prior ref-head authority.
    pub fn begin_restore(
        &self,
        parent_root_digest: &str,
        fence: GcFence,
        ref_epoch: String,
    ) -> Result<Self> {
        self.require_current_format()?;
        if self.gc_fence.is_some() {
            return Err(contract_error(
                "restore fencing requires an unfenced repository root",
            ));
        }
        if self.checkpoint.is_none()
            || !self.capsule_frontier.is_empty()
            || ref_epoch == self.ref_epoch
        {
            return Err(contract_error(
                "restore fencing requires a checkpointed root and a new ref epoch",
            ));
        }
        let root = Self {
            version: ROOT_VERSION,
            repository_id: self.repository_id.clone(),
            ref_epoch,
            generation: self.generation,
            parent_root_digest: Some(parent_root_digest.to_owned()),
            latest_transaction_base_digest: None,
            refs: self.refs.clone(),
            peeled_refs: self.peeled_refs.clone(),
            head: self.head.clone(),
            checkpoint: self.checkpoint.clone(),
            history: self.history.clone(),
            capsule_frontier: Vec::new(),
            compacted_ref_transactions: BTreeMap::new(),
            delta_depth: 0,
            gc_fence: Some(fence),
            capabilities: self.capabilities.clone(),
        };
        validate_root(&root)?;
        Ok(root)
    }

    /// Remove the exact GC fence after its sweep finishes.
    pub fn end_gc(&self, parent_root_digest: &str, fence_id: &str) -> Result<Self> {
        self.require_current_format()?;
        if self.gc_fence.as_ref().map(GcFence::id) != Some(fence_id) {
            return Err(contract_error("GC fence owner does not match"));
        }
        let mut root = self.clone();
        root.parent_root_digest = Some(parent_root_digest.to_owned());
        root.gc_fence = None;
        validate_root(&root)?;
        Ok(root)
    }

    /// Replace only the retained history frontier under the active GC fence.
    pub fn replace_history(
        &self,
        parent_root_digest: &str,
        history: HistorySegmentPointer,
    ) -> Result<Self> {
        self.require_current_format()?;
        if self.gc_fence.is_none() {
            return Err(contract_error(
                "history replacement requires an active GC fence",
            ));
        }
        let checkpoint = self
            .checkpoint
            .as_ref()
            .ok_or_else(|| contract_error("history replacement requires a current checkpoint"))?;
        if history.covered_generation() != checkpoint.covered_generation()
            || history.covered_root_digest() != checkpoint.covered_root_digest()
        {
            return Err(contract_error(
                "history replacement must retain the current checkpoint frontier",
            ));
        }
        let mut root = self.clone();
        root.parent_root_digest = Some(parent_root_digest.to_owned());
        root.history = Some(history);
        validate_root(&root)?;
        Ok(root)
    }

    /// Atomically restore refs, HEAD, and checkpoint under a new ref authority epoch.
    pub fn restore_checkpoint(
        &self,
        parent_root_digest: &str,
        checkpoint: CheckpointPointer,
        refs: BTreeMap<String, String>,
        peeled_refs: BTreeMap<String, String>,
        head: String,
    ) -> Result<Self> {
        self.require_current_format()?;
        if self.gc_fence.is_none() {
            return Err(contract_error(
                "checkpoint restore requires an active GC fence",
            ));
        }
        if checkpoint.covered_generation != self.generation
            || checkpoint.covered_root_digest != parent_root_digest
        {
            return Err(contract_error(
                "restore checkpoint does not cover the exact fenced root",
            ));
        }
        let root = Self {
            version: ROOT_VERSION,
            repository_id: self.repository_id.clone(),
            ref_epoch: self.ref_epoch.clone(),
            generation: self
                .generation
                .checked_add(1)
                .ok_or_else(|| contract_error("root generation overflowed"))?,
            parent_root_digest: Some(parent_root_digest.to_owned()),
            latest_transaction_base_digest: None,
            refs,
            peeled_refs,
            head,
            checkpoint: Some(checkpoint),
            history: self.history.clone(),
            capsule_frontier: Vec::new(),
            compacted_ref_transactions: BTreeMap::new(),
            delta_depth: 0,
            gc_fence: self.gc_fence.clone(),
            capabilities: self.capabilities.clone(),
        };
        validate_root(&root)?;
        Ok(root)
    }

    /// Upgrade a drained tagged repository while folding its exact captured ref heads.
    ///
    /// The caller holds exclusive GC/writer admission. Checkpoint and history
    /// authenticate the captured state; changing the epoch retires every old
    /// ref-head record, including one written late by a paused v1 process.
    pub fn upgrade_ref_checkpoint(
        &self,
        parent_root_digest: &str,
        checkpoint: CheckpointPointer,
        history: HistorySegmentPointer,
        refs: BTreeMap<String, String>,
        peeled_refs: BTreeMap<String, String>,
        compacted_ref_transactions: BTreeMap<String, String>,
        ref_epoch: String,
    ) -> Result<Self> {
        self.upgrade_base(ref_epoch)?.install_ref_checkpoint(
            parent_root_digest,
            checkpoint,
            history,
            refs,
            peeled_refs,
            compacted_ref_transactions,
        )
    }

    /// Upgrade an exact unborn repository without fabricating a Git checkpoint.
    ///
    /// The caller proves there are no visible per-ref heads under exclusive
    /// writer admission. Any published state requires the checkpoint upgrade.
    pub fn upgrade_unborn(&self, parent_root_digest: &str, ref_epoch: String) -> Result<Self> {
        if self.generation != 0
            || !self.refs.is_empty()
            || self.checkpoint.is_some()
            || !self.capsule_frontier.is_empty()
            || !self.compacted_ref_transactions.is_empty()
        {
            return Err(contract_error(
                "published repositories require a captured checkpoint upgrade",
            ));
        }
        let mut root = self.upgrade_base(ref_epoch)?;
        root.parent_root_digest = Some(parent_root_digest.to_owned());
        validate_root(&root)?;
        Ok(root)
    }

    fn upgrade_base(&self, ref_epoch: String) -> Result<Self> {
        if self.version != 1 || self.gc_fence.is_some() || ref_epoch == self.ref_epoch {
            return Err(contract_error(
                "format upgrade requires an unfenced v1 root and a new ref epoch",
            ));
        }
        validate_content_hash(&ref_epoch, "upgraded ref epoch", "capsule-protocol root")?;
        let mut root = self.clone();
        root.version = ROOT_VERSION;
        root.ref_epoch = ref_epoch;
        Ok(root)
    }

    /// Return the authenticated repository-root wire version.
    #[must_use]
    pub const fn format(&self) -> u32 {
        self.version
    }

    /// Reject ordinary writes to a tagged v1 repository before publication effects.
    ///
    /// Existing bytes remain readable. Only the explicit writer-drained upgrade
    /// may change the format and retire the previous ref authority epoch.
    pub fn require_current_format(&self) -> Result<()> {
        if self.version != ROOT_VERSION {
            return Err(MetadataError::RepositoryFormatUpgradeRequired {
                found: self.version,
                supported: ROOT_VERSION,
            });
        }
        Ok(())
    }

    /// Return the repository identity bound into every generation.
    #[must_use]
    pub fn repository_id(&self) -> &str {
        &self.repository_id
    }

    /// Return the authority epoch required for independently mutable ref heads.
    #[must_use]
    pub fn ref_epoch(&self) -> &str {
        &self.ref_epoch
    }

    /// Return the monotonically increasing repository generation.
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Return the exact previous root identity for a non-zero generation.
    #[must_use]
    pub fn parent_root_digest(&self) -> Option<&str> {
        self.parent_root_digest.as_deref()
    }

    /// Return the complete advertised ref map.
    #[must_use]
    pub fn refs(&self) -> &BTreeMap<String, String> {
        &self.refs
    }

    /// Return annotated-tag peeled targets.
    #[must_use]
    pub fn peeled_refs(&self) -> &BTreeMap<String, String> {
        &self.peeled_refs
    }

    /// Return the symbolic HEAD branch.
    #[must_use]
    pub fn head(&self) -> &str {
        &self.head
    }

    /// Return the complete checkpoint pinned by this generation, when present.
    #[must_use]
    pub fn checkpoint(&self) -> Option<&CheckpointPointer> {
        self.checkpoint.as_ref()
    }

    /// Return the newest authenticated checkpoint-history segment.
    #[must_use]
    pub fn history(&self) -> Option<&HistorySegmentPointer> {
        self.history.as_ref()
    }

    /// Return the active exclusive GC fence, when present.
    #[must_use]
    pub fn gc_fence(&self) -> Option<&GcFence> {
        self.gc_fence.as_ref()
    }

    /// Return the bounded post-checkpoint capsule frontier.
    #[must_use]
    pub fn capsule_frontier(&self) -> &[CapsulePointer] {
        &self.capsule_frontier
    }

    /// Return journal positions already folded into the checkpoint and root refs.
    #[must_use]
    pub fn compacted_ref_transactions(&self) -> &BTreeMap<String, String> {
        &self.compacted_ref_transactions
    }

    /// Return whether retained root evidence contains an exact transaction.
    #[must_use]
    pub fn contains_transaction(&self, transaction_id: &str) -> bool {
        self.capsule_frontier
            .iter()
            .any(|run| run.transaction_ids.iter().any(|id| id == transaction_id))
    }

    fn validate_history_successor(
        &self,
        covered_root_digest: &str,
        candidate: Option<&HistorySegmentPointer>,
        requires_new_segment: bool,
    ) -> Result<()> {
        if !requires_new_segment {
            if candidate != self.history.as_ref() {
                return Err(contract_error(
                    "checkpoint without new transactions must preserve history",
                ));
            }
            return Ok(());
        }
        let candidate = candidate.ok_or_else(|| {
            contract_error("checkpoint must retain compacted transactions in history")
        })?;
        if candidate.covered_root_digest() != covered_root_digest
            || candidate.previous_segment_hash()
                != self.history.as_ref().map(|history| history.hash())
        {
            return Err(contract_error(
                "checkpoint history does not extend the exact root history",
            ));
        }
        Ok(())
    }
}

/// A verified root plus its exact encoded bytes and content digest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootRecord {
    root: RepositoryRoot,
    bytes: Bytes,
    digest: String,
}

impl RootRecord {
    /// Validate and encode one root into a checksummed bounded envelope.
    pub fn encode(root: RepositoryRoot) -> Result<Self> {
        validate_root(&root)?;
        let payload = serde_json::to_vec(&root).map_err(|source| {
            MetadataError::Internal(format!("root serialization failed: {source}"))
        })?;
        let payload_length = u64::try_from(payload.len())
            .map_err(|_| contract_error("root payload length cannot be represented as u64"))?;
        let mut bytes = Vec::with_capacity(ROOT_HEADER_BYTES + payload.len() + ROOT_DIGEST_BYTES);
        bytes.extend_from_slice(ROOT_MAGIC);
        bytes.extend_from_slice(&root.version.to_be_bytes());
        bytes.extend_from_slice(&payload_length.to_be_bytes());
        bytes.extend_from_slice(&payload);
        let digest = blake3::hash(&bytes);
        bytes.extend_from_slice(digest.as_bytes());
        enforce_root_size(bytes.len())?;
        Ok(Self {
            root,
            bytes: Bytes::from(bytes),
            digest: digest.to_hex().to_string(),
        })
    }

    /// Decode and verify one complete bounded repository-root envelope.
    pub fn decode(bytes: Bytes) -> Result<Self> {
        if bytes.len() as u64 > MAX_ROOT_BYTES {
            return Err(corrupt(format!(
                "root exceeds its {MAX_ROOT_BYTES}-byte limit"
            )));
        }
        if bytes.len() < ROOT_HEADER_BYTES + ROOT_DIGEST_BYTES {
            return Err(corrupt("root is shorter than its envelope"));
        }
        if &bytes[..ROOT_MAGIC.len()] != ROOT_MAGIC {
            return Err(corrupt("root magic is invalid"));
        }
        let version = u32::from_be_bytes(
            bytes[8..12]
                .try_into()
                .map_err(|_| corrupt("root version is truncated"))?,
        );
        if !matches!(version, 1 | 2) {
            return Err(corrupt(format!(
                "root envelope must use version {ROOT_VERSION}"
            )));
        }
        let payload_length = u64::from_be_bytes(
            bytes[12..20]
                .try_into()
                .map_err(|_| corrupt("root payload length is truncated"))?,
        );
        let payload_length = usize::try_from(payload_length)
            .map_err(|_| corrupt("root payload length cannot be represented"))?;
        let payload_end = ROOT_HEADER_BYTES
            .checked_add(payload_length)
            .ok_or_else(|| corrupt("root payload length overflowed"))?;
        if payload_end.checked_add(ROOT_DIGEST_BYTES) != Some(bytes.len()) {
            return Err(corrupt("root payload length does not match its envelope"));
        }
        let actual_digest = blake3::hash(&bytes[..payload_end]);
        if actual_digest.as_bytes() != &bytes[payload_end..] {
            return Err(corrupt("root digest does not match"));
        }
        let root: RepositoryRoot =
            serde_json::from_slice(&bytes[ROOT_HEADER_BYTES..payload_end])
                .map_err(|source| corrupt(format!("root payload is invalid JSON: {source}")))?;
        if root.version != version {
            return Err(corrupt("root payload and envelope versions differ"));
        }
        validate_root(&root).map_err(|error| corrupt(error.to_string()))?;
        let canonical = serde_json::to_vec(&root).map_err(|source| {
            MetadataError::Internal(format!("root reserialization failed: {source}"))
        })?;
        if canonical.as_slice() != &bytes[ROOT_HEADER_BYTES..payload_end] {
            return Err(corrupt("root payload is not canonically encoded"));
        }
        Ok(Self {
            root,
            bytes,
            digest: actual_digest.to_hex().to_string(),
        })
    }

    /// Return the validated repository-root payload.
    #[must_use]
    pub fn root(&self) -> &RepositoryRoot {
        &self.root
    }

    /// Return the exact encoded root bytes.
    #[must_use]
    pub fn bytes(&self) -> &Bytes {
        &self.bytes
    }

    /// Return the BLAKE3 identity of the encoded root envelope.
    #[must_use]
    pub fn digest(&self) -> &str {
        &self.digest
    }
}

pub(super) fn validate_capsule_pointer(pointer: &CapsulePointer) -> Result<()> {
    validate_content_hash(&pointer.hash, "root capsule hash", "capsule-protocol root")?;
    validate_content_hash(
        &pointer.newest_base_root_digest,
        "root capsule base digest",
        "capsule-protocol root",
    )?;
    super::run::validate_level_count(
        pointer.level,
        usize::try_from(pointer.capsule_count)
            .map_err(|_| contract_error("root capsule count cannot be represented"))?,
    )
    .map_err(|_| contract_error("root capsule run descriptor is invalid"))?;
    if pointer.size == 0
        || usize::try_from(pointer.capsule_count).ok() != Some(pointer.transaction_ids.len())
    {
        return Err(contract_error("root capsule run descriptor is invalid"));
    }
    let mut transactions = BTreeSet::new();
    for transaction_id in &pointer.transaction_ids {
        validate_content_hash(
            transaction_id,
            "root transaction id",
            "capsule-protocol root",
        )?;
        if !transactions.insert(transaction_id) {
            return Err(contract_error(
                "root capsule run repeats a transaction identity",
            ));
        }
    }
    validate_content_hash(
        &pointer.footer_hash,
        "root capsule footer hash",
        "capsule-protocol root",
    )?;
    if pointer.control_offset == 0
        || pointer.control_size == 0
        || pointer.control_offset.checked_add(pointer.control_size) != Some(pointer.size)
    {
        return Err(contract_error(
            "root capsule control suffix is out of bounds",
        ));
    }
    Ok(())
}

pub(super) fn validate_checkpoint_pointer(pointer: &CheckpointPointer) -> Result<()> {
    if super::layered::checkpoint_maximum_bytes(pointer.format).is_none() {
        return Err(contract_error("checkpoint format is unsupported"));
    }
    if let Some(cache) = &pointer.ref_heads {
        cache.validate(pointer.control_offset)?;
    }
    validate_content_hash(
        &pointer.hash,
        "root checkpoint hash",
        "capsule-protocol root",
    )?;
    validate_content_hash(
        &pointer.covered_root_digest,
        "root checkpoint covered digest",
        "capsule-protocol root",
    )?;
    validate_content_hash(
        &pointer.footer_hash,
        "root checkpoint footer hash",
        "capsule-protocol root",
    )?;
    if pointer.size == 0
        || pointer.pack_count == 0
        || pointer.object_count == 0
        || pointer.control_size == 0
        || pointer.control_offset >= pointer.size
        || pointer.control_offset.checked_add(pointer.control_size) != Some(pointer.size)
    {
        return Err(contract_error("checkpoint descriptor is out of bounds"));
    }
    Ok(())
}

fn validate_gc_fence(fence: &GcFence) -> Result<()> {
    validate_content_hash(&fence.id, "root GC fence id", "capsule-protocol root")?;
    if fence.expires_at_unix == 0 {
        return Err(contract_error("root GC fence expiry must be non-zero"));
    }
    Ok(())
}

fn validate_root(root: &RepositoryRoot) -> Result<()> {
    if !matches!(root.version, 1 | 2) {
        return Err(corrupt(format!("root must use version {ROOT_VERSION}")));
    }
    validate_content_hash(
        &root.repository_id,
        "root repository id",
        "capsule-protocol root",
    )?;
    validate_content_hash(&root.ref_epoch, "root ref epoch", "capsule-protocol root")?;
    if !root.head.starts_with("refs/heads/") || !valid_ref_name(&root.head) {
        return Err(contract_error("root HEAD must name a branch"));
    }
    for (name, oid) in root.refs.iter().chain(root.peeled_refs.iter()) {
        if !name.starts_with("refs/") || !valid_ref_name(name) {
            return Err(contract_error("root contains an invalid ref name"));
        }
        validate_sha1(oid, "root ref object id", "capsule-protocol root")?;
    }
    if !valid_ref_namespace(root.refs.keys().map(String::as_str)) {
        return Err(contract_error("root contains conflicting ref names"));
    }
    if root
        .peeled_refs
        .keys()
        .any(|name| !root.refs.contains_key(name))
    {
        return Err(contract_error(
            "root contains a peeled target without its ref",
        ));
    }
    for (name, transaction_id) in &root.compacted_ref_transactions {
        if !name.starts_with("refs/") || !valid_ref_name(name) {
            return Err(contract_error(
                "root contains an invalid compacted ref position",
            ));
        }
        validate_content_hash(
            transaction_id,
            "compacted ref transaction id",
            "capsule-protocol root",
        )?;
    }
    if root.capsule_frontier.len() > MAX_CAPSULE_FRONTIER || root.delta_depth > MAX_DELTA_DEPTH {
        return Err(contract_error(
            "root capsule frontier is not bounded by delta depth",
        ));
    }
    if root.generation == 0 {
        if root.latest_transaction_base_digest.is_some()
            || root.checkpoint.is_some()
            || root.history.is_some()
            || !root.capsule_frontier.is_empty()
            || !root.compacted_ref_transactions.is_empty()
        {
            return Err(contract_error(
                "generation-zero root cannot have publication state",
            ));
        }
        if let Some(parent) = root.parent_root_digest.as_deref() {
            validate_content_hash(parent, "root parent digest", "capsule-protocol root")?;
        }
    } else {
        let parent = root
            .parent_root_digest
            .as_deref()
            .ok_or_else(|| contract_error("non-zero root generation requires a parent digest"))?;
        validate_content_hash(parent, "root parent digest", "capsule-protocol root")?;
    }
    if let Some(fence) = &root.gc_fence {
        validate_gc_fence(fence)?;
    }
    if let Some(checkpoint) = &root.checkpoint {
        validate_checkpoint_pointer(checkpoint)?;
        if checkpoint.covered_generation > root.generation {
            return Err(contract_error(
                "checkpoint must cover a generation before its publishing root",
            ));
        }
    }
    if root.checkpoint.is_some() != root.history.is_some() {
        return Err(contract_error(
            "checkpoint and retained history must be published together",
        ));
    }
    if let Some(history) = &root.history {
        super::history::validate_history_pointer(history)?;
        if history.covered_generation() > root.generation {
            return Err(contract_error(
                "history segment must cover a generation before its publishing root",
            ));
        }
    }
    let mut capsules = BTreeSet::new();
    let mut transactions = BTreeSet::new();
    let mut previous_level = None;
    let mut capsule_count = 0_u32;
    for run in &root.capsule_frontier {
        validate_capsule_pointer(run)?;
        if previous_level.is_some_and(|level| level < run.level) {
            return Err(contract_error(
                "root capsule run levels must be non-increasing",
            ));
        }
        previous_level = Some(run.level);
        capsule_count = capsule_count
            .checked_add(run.capsule_count)
            .ok_or_else(|| contract_error("root capsule count overflowed"))?;
        if !capsules.insert(run.hash.as_str()) {
            return Err(contract_error("root capsule frontier repeats a run"));
        }
        for transaction_id in &run.transaction_ids {
            if !transactions.insert(transaction_id.as_str()) {
                return Err(contract_error(
                    "root capsule frontier repeats a transaction",
                ));
            }
        }
    }
    if capsule_count != root.delta_depth {
        return Err(contract_error(
            "root delta depth does not equal its capsule run inventory",
        ));
    }
    match (
        root.capsule_frontier.last(),
        root.latest_transaction_base_digest.as_deref(),
    ) {
        (None, None) => {}
        (Some(run), Some(base)) if run.newest_base_root_digest == base => {
            validate_content_hash(
                base,
                "latest transaction base digest",
                "capsule-protocol root",
            )?;
        }
        _ => {
            return Err(contract_error(
                "latest transaction base does not match the capsule frontier",
            ));
        }
    }
    Ok(())
}

fn enforce_root_size(size: usize) -> Result<()> {
    if size as u64 > MAX_ROOT_BYTES {
        return Err(contract_error(format!(
            "root exceeds its {MAX_ROOT_BYTES}-byte limit"
        )));
    }
    Ok(())
}

fn contract_error(reason: impl Into<String>) -> MetadataError {
    MetadataError::CapsuleContract {
        record: "root",
        reason: reason.into(),
    }
}

fn corrupt(reason: impl Into<String>) -> MetadataError {
    MetadataError::CorruptObject {
        path: "capsule-protocol root".to_owned(),
        reason: reason.into(),
    }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, clippy::expect_used, reason = "test assertions")]
mod tests {
    use super::*;

    #[test]
    fn pristine_origin_requires_every_initial_authority_field() {
        type Change = (&'static str, fn(&mut RepositoryRoot));
        let changes: &[Change] = &[
            ("version", |root| root.version = 3),
            ("repository identity", |root| {
                root.repository_id = "2".repeat(64)
            }),
            ("invalid identity", |root| {
                root.repository_id.clear();
                root.ref_epoch.clear();
            }),
            ("epoch", |root| root.ref_epoch = "2".repeat(64)),
            ("generation", |root| root.generation = 1),
            ("parent", |root| {
                root.parent_root_digest = Some("2".repeat(64))
            }),
            ("transaction base", |root| {
                root.latest_transaction_base_digest = Some("2".repeat(64))
            }),
            ("refs", |root| {
                root.refs.insert("refs/heads/main".into(), "a".repeat(40));
            }),
            ("peeled refs", |root| {
                root.peeled_refs
                    .insert("refs/tags/v1".into(), "a".repeat(40));
            }),
            ("HEAD", |root| root.head = "refs/tags/v1".into()),
            ("checkpoint", |root| {
                root.checkpoint = checkpointed_record().root().checkpoint.clone()
            }),
            ("history", |root| {
                root.history = checkpointed_record().root().history.clone()
            }),
            ("frontier", |root| {
                root.capsule_frontier.push(
                    CapsulePointer::new(
                        "2".repeat(64),
                        2,
                        1,
                        1,
                        "3".repeat(64),
                        0,
                        vec!["4".repeat(64)],
                        "5".repeat(64),
                    )
                    .unwrap(),
                );
            }),
            ("compacted positions", |root| {
                root.compacted_ref_transactions
                    .insert("refs/heads/main".into(), "2".repeat(64));
            }),
            ("depth", |root| root.delta_depth = 1),
            ("fence", |root| {
                root.gc_fence = Some(GcFence::new("2".repeat(64), 1).unwrap())
            }),
            ("capabilities", |root| {
                root.capabilities.insert("unknown".into());
            }),
        ];
        for version in [1, 2] {
            let mut origin = RepositoryRoot::initial(&"1".repeat(64), "refs/heads/main").unwrap();
            origin.version = version;
            let mut alternate_head = origin.clone();
            alternate_head.head = "refs/heads/topic".into();
            assert!(alternate_head.is_pristine_origin());
            let encoded = RootRecord::encode(origin.clone()).unwrap();
            assert!(
                RootRecord::decode(encoded.bytes().clone())
                    .unwrap()
                    .root()
                    .is_pristine_origin()
            );
            for &(name, change) in changes {
                let mut changed = origin.clone();
                change(&mut changed);
                assert!(!changed.is_pristine_origin(), "version {version}: {name}");
            }
        }
    }

    #[test]
    fn pristine_origin_refuses_an_unborn_upgrade_successor() {
        let mut original = RepositoryRoot::initial(&"1".repeat(64), "refs/heads/main").unwrap();
        original.version = 1;
        let record = RootRecord::encode(original).unwrap();
        let successor = record
            .root()
            .upgrade_unborn(record.digest(), "2".repeat(64))
            .unwrap();
        assert!(record.root().is_pristine_origin());
        assert!(!successor.is_pristine_origin());
    }

    #[test]
    fn run_pointer_requires_explicit_control_suffix() {
        let pointer = CapsulePointer::new(
            "1".repeat(64),
            200,
            100,
            100,
            "2".repeat(64),
            0,
            vec!["3".repeat(64)],
            "4".repeat(64),
        )
        .unwrap();
        for field in ["control_offset", "control_size", "footer_hash"] {
            let mut encoded = serde_json::to_value(&pointer).unwrap();
            encoded.as_object_mut().unwrap().remove(field);
            assert!(
                serde_json::from_value::<CapsulePointer>(encoded).is_err(),
                "missing {field}"
            );
        }
        assert!(
            CapsulePointer::new(
                "1".repeat(64),
                200,
                0,
                0,
                "",
                0,
                vec!["3".repeat(64)],
                "4".repeat(64),
            )
            .is_err()
        );
    }

    #[test]
    fn run_pointer_validates_bounded_size_class_counts() {
        let transactions = (1..=500)
            .map(|sequence| format!("{sequence:064x}"))
            .collect::<Vec<_>>();
        let pointer = CapsulePointer::new(
            "1".repeat(64),
            200,
            100,
            100,
            "2".repeat(64),
            9,
            transactions.clone(),
            "4".repeat(64),
        )
        .unwrap();

        assert_eq!(pointer.capsule_count(), 500);
        assert!(
            CapsulePointer::new(
                pointer.hash(),
                pointer.size(),
                pointer.control_offset(),
                pointer.control_size(),
                pointer.footer_hash(),
                8,
                transactions,
                pointer.newest_base_root_digest(),
            )
            .is_err()
        );
    }

    #[test]
    fn root_round_trip_preserves_digest_and_generation() {
        let root = RepositoryRoot::initial(&"1".repeat(64), "refs/heads/main").unwrap();
        let encoded = RootRecord::encode(root).unwrap();

        let decoded = RootRecord::decode(encoded.bytes().clone()).unwrap();

        assert_eq!(decoded.digest(), encoded.digest());
        assert_eq!(decoded.root().generation(), 0);
    }

    #[test]
    fn root_rejects_corrupt_digest() {
        let root = RepositoryRoot::initial(&"1".repeat(64), "refs/heads/main").unwrap();
        let encoded = RootRecord::encode(root).unwrap();
        let mut bytes = encoded.bytes().to_vec();
        let last = bytes.len() - 1;
        bytes[last] ^= 1;

        let error = RootRecord::decode(Bytes::from(bytes)).expect_err("corruption must fail");

        assert!(matches!(error, MetadataError::CorruptObject { .. }));
    }

    #[test]
    fn root_rejects_envelopes_and_payloads_without_read_retention() {
        let root = RepositoryRoot::initial(&"1".repeat(64), "refs/heads/main").unwrap();
        for (envelope_version, payload_version) in [(4_u32, ROOT_VERSION), (ROOT_VERSION, 4)] {
            let mut payload = serde_json::to_value(&root).unwrap();
            payload["version"] = serde_json::json!(payload_version);
            let payload = serde_json::to_vec(&payload).unwrap();
            let mut bytes = ROOT_MAGIC.to_vec();
            bytes.extend_from_slice(&envelope_version.to_be_bytes());
            bytes.extend_from_slice(&(payload.len() as u64).to_be_bytes());
            bytes.extend_from_slice(&payload);
            bytes.extend_from_slice(blake3::hash(&bytes).as_bytes());
            assert!(matches!(RootRecord::decode(bytes.into()),
                Err(MetadataError::CorruptObject { reason, .. }) if reason.contains("version")));
        }
    }

    fn advance_with_synthetic_run(record: &RootRecord, sequence: u64) -> Result<RootRecord> {
        let transaction_id = format!("{:064x}", sequence + 10);
        let mut frontier = record.root().capsule_frontier().to_vec();
        let mut level = 0_u8;
        let mut transaction_ids = vec![transaction_id.clone()];
        while frontier
            .last()
            .is_some_and(|pointer| pointer.level() == level)
        {
            let older = frontier
                .pop()
                .ok_or_else(|| contract_error("synthetic frontier became empty"))?;
            let mut merged = older.transaction_ids().to_vec();
            merged.extend(transaction_ids);
            transaction_ids = merged;
            level += 1;
        }
        frontier.push(CapsulePointer::new(
            format!(
                "{:064x}",
                sequence.saturating_mul(16) + u64::from(level) + 1
            ),
            2,
            1,
            1,
            "f".repeat(64),
            level,
            transaction_ids,
            record.digest(),
        )?);
        RootRecord::encode(record.root().advance(
            record.digest(),
            BTreeMap::new(),
            BTreeMap::new(),
            frontier,
            &transaction_id,
        )?)
    }

    #[test]
    fn delta_limit_requires_checkpoint_before_transaction_501() {
        let mut record = RootRecord::encode(
            RepositoryRoot::initial(&"1".repeat(64), "refs/heads/main").unwrap(),
        )
        .unwrap();
        for generation in 0..MAX_DELTA_DEPTH {
            record = advance_with_synthetic_run(&record, u64::from(generation)).unwrap();
        }

        let error = advance_with_synthetic_run(&record, u64::from(MAX_DELTA_DEPTH))
            .expect_err("checkpoint must bound the transaction window");

        assert!(matches!(error, MetadataError::CapsuleContract { .. }));
    }

    fn checkpointed_record() -> RootRecord {
        let mut record = RootRecord::encode(
            RepositoryRoot::initial(&"1".repeat(64), "refs/heads/main").unwrap(),
        )
        .unwrap();
        for generation in 0..10 {
            record = advance_with_synthetic_run(&record, generation).unwrap();
        }
        let pointer = CheckpointPointer::new_layered(
            "b".repeat(64),
            100,
            0,
            100,
            "0".repeat(64),
            record.root().generation(),
            record.digest(),
            1,
            1,
        )
        .unwrap();
        let history = crate::capsule_protocol::HistorySegment::build(
            pointer.clone(),
            None,
            crate::capsule_protocol::HistorySegmentState::new(
                BTreeMap::new(),
                BTreeMap::new(),
                "refs/heads/main".to_owned(),
                BTreeMap::new(),
                record.root().capsule_frontier().to_vec(),
            ),
        )
        .unwrap()
        .pointer()
        .unwrap();
        let checkpoint_root = record
            .root()
            .install_checkpoint(record.digest(), pointer, Some(history))
            .unwrap();
        RootRecord::encode(checkpoint_root).unwrap()
    }

    #[test]
    fn root_rejects_retired_or_implicit_checkpoint_formats() {
        let record = checkpointed_record();
        let payload = serde_json::to_string(record.root()).unwrap();
        let field = format!("\"format\":{},", super::super::layered::CHECKPOINT_VERSION);
        assert_eq!(payload.matches(&field).count(), 1);
        for replacement in [
            "",
            "\"format\":0,",
            "\"format\":2,",
            "\"format\":9,",
            "\"format\":10,",
            "\"format\":11,",
            "\"format\":3,",
            "\"format\":4,",
            "\"format\":5,",
            "\"format\":6,",
            "\"format\":7,",
            "\"format\":8,",
        ] {
            let payload = payload.replace(&field, replacement);
            // Recompute the envelope digest so only format admission can fail.
            let mut bytes = ROOT_MAGIC.to_vec();
            bytes.extend_from_slice(&ROOT_VERSION.to_be_bytes());
            bytes.extend_from_slice(&(payload.len() as u64).to_be_bytes());
            bytes.extend_from_slice(payload.as_bytes());
            bytes.extend_from_slice(blake3::hash(&bytes).as_bytes());

            let error = RootRecord::decode(Bytes::from(bytes))
                .expect_err("retired or implicit checkpoint format must fail");

            assert!(matches!(error, MetadataError::CorruptObject { reason, .. }
                if reason.contains("format")));
        }
    }

    #[test]
    fn checkpoint_resets_frontier_before_the_next_push() {
        let checkpoint_record = checkpointed_record();

        let next = advance_with_synthetic_run(&checkpoint_record, 100)
            .unwrap()
            .root()
            .clone();

        assert_eq!(checkpoint_record.root().capsule_frontier().len(), 0);
        assert_eq!(next.capsule_frontier().len(), 1);
        assert_eq!(checkpoint_record.root().generation(), 10);
        assert_eq!(next.generation(), 11);
    }

    #[test]
    fn gc_fence_preserves_logical_state_and_blocks_publication() {
        let initial = RootRecord::encode(
            RepositoryRoot::initial(&"1".repeat(64), "refs/heads/main").unwrap(),
        )
        .unwrap();
        let published = advance_with_synthetic_run(&initial, 1).unwrap();
        let fence = GcFence::new("f".repeat(64), 1).unwrap();
        let fenced = RootRecord::encode(
            published
                .root()
                .begin_gc(published.digest(), fence)
                .unwrap(),
        )
        .unwrap();

        assert_eq!(fenced.root().generation(), published.root().generation());
        assert_eq!(fenced.root().refs(), published.root().refs());
        assert_eq!(
            fenced.root().capsule_frontier(),
            published.root().capsule_frontier()
        );
        assert!(advance_with_synthetic_run(&fenced, 2).is_err());

        let released = RootRecord::encode(
            fenced
                .root()
                .end_gc(fenced.digest(), &"f".repeat(64))
                .unwrap(),
        )
        .unwrap();
        assert!(released.root().gc_fence().is_none());
        assert!(advance_with_synthetic_run(&released, 2).is_ok());
    }

    #[test]
    fn head_retarget_preserves_publication_state_and_generation() {
        let initial = RootRecord::encode(
            RepositoryRoot::initial(&"1".repeat(64), "refs/heads/main").unwrap(),
        )
        .unwrap();
        let published = advance_with_synthetic_run(&initial, 1).unwrap();

        let retargeted = RootRecord::encode(
            published
                .root()
                .retarget_head(published.digest(), "refs/heads/main", "refs/heads/trunk")
                .unwrap(),
        )
        .unwrap();

        assert_eq!(
            retargeted.root().generation(),
            published.root().generation()
        );
        assert_eq!(retargeted.root().refs(), published.root().refs());
        assert_eq!(
            retargeted.root().capsule_frontier(),
            published.root().capsule_frontier()
        );
        assert_eq!(retargeted.root().head(), "refs/heads/trunk");
        assert_eq!(
            retargeted.root().parent_root_digest(),
            Some(published.digest())
        );
    }
}
