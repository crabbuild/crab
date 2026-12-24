use bytes::Bytes;
use serde::{Deserialize, Serialize};

use crate::error::{MetadataError, Result};
use crate::validation::{validate_content_hash, validate_sha1};

use super::root::validate_capsule_pointer;
use super::{CapsulePointer, valid_ref_name};

pub(in crate::capsule_protocol) mod cache;
pub use cache::RefHeadCache;
mod linked;
#[cfg(feature = "storage")]
pub(in crate::capsule_protocol) use linked::HistoryPages;
pub use linked::RefHistory;

const REF_HEAD_VERSION: u32 = 1;
/// Maximum number of independently mutable ref heads accepted for one repository.
pub const MAX_CAPSULE_REF_HEADS: usize = 1_000_000;
/// Maximum immutable run segments retained by one independently mutable ref.
pub const MAX_CAPSULE_REF_FRONTIER: usize = 64;
/// Three runs of 64 publications take about 15 KiB in each of a head's two states.
const MAX_LINKED_HEAD_BYTES: usize = 64 * 1024;

/// One visible or prepared ref value and its bounded immutable capsule frontier.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CapsuleRefState {
    oid: Option<String>,
    peeled_oid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    checkpoint_transaction_id: Option<String>,
    transaction_id: Option<String>,
    frontier: Vec<CapsulePointer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    prior: Option<u32>,
    // Capture-local expansion must never change CAS bytes or checkpoint caches.
    #[serde(skip)]
    resolved: Option<(Option<String>, Vec<CapsulePointer>)>,
}

impl CapsuleRefState {
    /// Rebase a ref onto a checkpoint plus its uncheckpointed capsule suffix.
    pub fn from_checkpoint(
        checkpoint_transaction_id: String,
        oid: Option<String>,
        peeled_oid: Option<String>,
        transaction_id: Option<String>,
        frontier: Vec<CapsulePointer>,
    ) -> Result<Self> {
        let state = Self {
            oid,
            peeled_oid,
            checkpoint_transaction_id: Some(checkpoint_transaction_id),
            transaction_id,
            frontier,
            prior: Some(0),
            resolved: None,
        };
        validate_state(&state)?;
        Ok(state)
    }

    /// Return the ref object ID, or `None` for an unborn or deleted ref.
    #[must_use]
    pub fn oid(&self) -> Option<&str> {
        self.oid.as_deref()
    }

    /// Return the optional peeled object ID for an annotated tag.
    #[must_use]
    pub fn peeled_oid(&self) -> Option<&str> {
        self.peeled_oid.as_deref()
    }

    /// Return the last transaction committed to this ref after the compacted root.
    #[must_use]
    pub fn transaction_id(&self) -> Option<&str> {
        self.transaction_id.as_deref()
    }

    /// Return the checkpoint transaction immediately preceding this frontier.
    #[must_use]
    pub fn checkpoint_transaction_id(&self) -> Option<&str> {
        match &self.resolved {
            Some((base, _)) => base.as_deref(),
            None => self.checkpoint_transaction_id.as_deref(),
        }
    }

    /// Return the bounded immutable capsule runs needed by this ref.
    #[must_use]
    pub fn frontier(&self) -> &[CapsulePointer] {
        self.resolved
            .as_ref()
            .map_or(&self.frontier, |(_, runs)| runs)
    }

    /// Reconstruct a tagged format-1 state from a complete run inventory.
    /// Current writers use `append_linked` with an authenticated predecessor page.
    pub fn successor(
        &self,
        oid: Option<String>,
        peeled_oid: Option<String>,
        transaction_id: String,
        frontier: Vec<CapsulePointer>,
    ) -> Result<Self> {
        let state = Self {
            oid,
            peeled_oid,
            checkpoint_transaction_id: self.checkpoint_transaction_id.clone(),
            transaction_id: Some(transaction_id),
            frontier,
            prior: None,
            resolved: None,
        };
        validate_state(&state)?;
        Ok(state)
    }
}

/// Per-ref mutable authority; prepared state is visible only after its transaction commits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CapsuleRefHead {
    version: u32,
    ref_name: String,
    ref_epoch: String,
    committed: CapsuleRefState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    prepared: Option<CapsulePreparedRefState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    direct: Option<(uuid::Uuid, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CapsulePreparedRefState {
    activation_id: String,
    state: CapsuleRefState,
}

/// One publication that a durable log accepted ahead of the origin.
///
/// The origin can hold it in a run together with later publications, so this
/// states only what the publication changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AcceptedPublication {
    /// Root authority epoch of every ref that moved.
    pub ref_epoch: String,
    /// Run that holds this publication alone.
    pub leaf: CapsulePointer,
    /// Refs that moved, in transaction order.
    pub refs: Vec<AcceptedRef>,
}

/// One ref that a logged publication moved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AcceptedRef {
    pub name: String,
    /// Transaction the ref showed immediately before this one.
    pub predecessor: Option<String>,
    pub oid: Option<String>,
    pub peeled_oid: Option<String>,
    /// Ref whose current tip the visibility evidence builds on, if not this one.
    ///
    /// The origin must show that tip first, and this ref before the tip moves on.
    /// Otherwise a checkpoint could drop the closure that the evidence needs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lender: Option<String>,
}

impl AcceptedPublication {
    /// Transaction that every ref shows from here on.
    pub fn transaction_id(&self) -> Result<&str> {
        match self.leaf.transaction_ids() {
            [transaction] => Ok(transaction),
            _ => Err(contract_error("a logged leaf holds one publication")),
        }
    }
}

impl CapsuleRefHead {
    /// Build an empty journal head over one value already compacted into the root.
    pub fn from_root(
        ref_name: &str,
        ref_epoch: String,
        oid: Option<String>,
        peeled_oid: Option<String>,
    ) -> Result<Self> {
        let head = Self {
            version: REF_HEAD_VERSION,
            ref_name: ref_name.to_owned(),
            ref_epoch,
            committed: CapsuleRefState {
                oid,
                peeled_oid,
                checkpoint_transaction_id: None,
                transaction_id: None,
                frontier: Vec::new(),
                prior: None,
                resolved: None,
            },
            prepared: None,
            direct: None,
        };
        validate_head(&head)?;
        Ok(head)
    }

    /// Decode and validate one canonical ref-head body.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let head: Self =
            serde_json::from_slice(bytes).map_err(|source| MetadataError::CorruptObject {
                path: "capsule-protocol ref head".to_owned(),
                reason: format!("ref head is invalid JSON: {source}"),
            })?;
        validate_head(&head).map_err(as_corruption)?;
        if head.encode()?.as_ref() != bytes {
            return Err(corrupt("ref head is not canonically encoded"));
        }
        Ok(head)
    }

    /// Encode this head as deterministic JSON.
    pub fn encode(&self) -> Result<Bytes> {
        validate_head(self)?;
        let bytes = serde_json::to_vec(self)
            .map(Bytes::from)
            .map_err(|source| {
                MetadataError::Internal(format!("capsule ref-head serialization failed: {source}"))
            })?;
        if bytes.len() > MAX_LINKED_HEAD_BYTES
            && (self.committed.prior.is_some()
                || self
                    .prepared
                    .as_ref()
                    .is_some_and(|p| p.state.prior.is_some()))
        {
            return Err(contract_error("linked ref head exceeds 64 KiB"));
        }
        Ok(bytes)
    }

    /// Return the canonical ref name protected by this head.
    #[must_use]
    pub fn ref_name(&self) -> &str {
        &self.ref_name
    }

    /// Return the root authority epoch under which this head is visible.
    #[must_use]
    pub fn ref_epoch(&self) -> &str {
        &self.ref_epoch
    }

    /// Bind a registered branch to its current publication domain until revocation.
    pub fn set_direct_grant(&mut self, grant: Option<(uuid::Uuid, String)>) {
        self.direct = grant;
    }

    /// Return the revocable token covered by this exact head's CAS.
    pub fn direct_grant(&self) -> Option<&(uuid::Uuid, String)> {
        self.direct.as_ref()
    }

    /// Resolve the state visible at a committed-transaction snapshot.
    #[must_use]
    pub fn visible<'a>(
        &'a self,
        active_transactions: &std::collections::BTreeSet<String>,
    ) -> &'a CapsuleRefState {
        self.prepared
            .as_ref()
            .filter(|prepared| active_transactions.contains(&prepared.activation_id))
            .map(|prepared| &prepared.state)
            .unwrap_or(&self.committed)
    }

    /// Return the publication attempt coordinating prepared state, if any.
    #[must_use]
    pub fn prepared_activation_id(&self) -> Option<&str> {
        self.prepared
            .as_ref()
            .map(|prepared| prepared.activation_id.as_str())
    }

    /// Return a direct, single-ref successor whose head CAS is the commit point.
    pub fn commit(&self, state: CapsuleRefState) -> Result<Self> {
        let head = Self {
            version: REF_HEAD_VERSION,
            ref_name: self.ref_name.clone(),
            ref_epoch: self.ref_epoch.clone(),
            committed: state,
            prepared: None,
            direct: None,
        };
        validate_head(&head)?;
        Ok(head)
    }

    /// Prepare a multi-ref successor while retaining the currently visible state.
    pub fn prepare(
        &self,
        visible: CapsuleRefState,
        activation_id: String,
        state: CapsuleRefState,
    ) -> Result<Self> {
        let head = Self {
            version: REF_HEAD_VERSION,
            ref_name: self.ref_name.clone(),
            ref_epoch: self.ref_epoch.clone(),
            committed: visible,
            direct: None,
            prepared: Some(CapsulePreparedRefState {
                activation_id,
                state,
            }),
        };
        validate_head(&head)?;
        Ok(head)
    }

    /// Build an inline state from a complete page without older leaves.
    pub fn successor_state(
        &self,
        active_transactions: &std::collections::BTreeSet<String>,
        oid: Option<String>,
        peeled_oid: Option<String>,
        transaction_id: String,
        frontier: Vec<CapsulePointer>,
    ) -> Result<CapsuleRefState> {
        let mut state = self.visible(active_transactions).successor(
            oid,
            peeled_oid,
            transaction_id,
            frontier,
        )?;
        state.prior = Some(0);
        state.validate_link()?;
        Ok(state)
    }
}

/// Encode one canonical ref name as a reversible object-key component.
#[must_use]
pub fn capsule_ref_name_key(ref_name: &str) -> String {
    let mut key = String::with_capacity(ref_name.len() * 2);
    for byte in ref_name.bytes() {
        use std::fmt::Write as _;
        let _ = write!(key, "{byte:02x}");
    }
    key
}

/// Decode one ref-head object-key component back to its canonical ref name.
pub fn capsule_ref_name_from_key(key: &str) -> Result<String> {
    if key.is_empty() || !key.len().is_multiple_of(2) {
        return Err(contract_error("ref-head object key is invalid"));
    }
    let bytes = key
        .as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| {
            let pair = std::str::from_utf8(pair)
                .map_err(|_| contract_error("ref-head object key is invalid UTF-8"))?;
            u8::from_str_radix(pair, 16)
                .map_err(|_| contract_error("ref-head object key is not hexadecimal"))
        })
        .collect::<Result<Vec<_>>>()?;
    let ref_name = String::from_utf8(bytes)
        .map_err(|_| contract_error("decoded ref-head object key is not UTF-8"))?;
    if !ref_name.starts_with("refs/") || !valid_ref_name(&ref_name) {
        return Err(contract_error(
            "decoded ref-head object key is not a canonical ref",
        ));
    }
    Ok(ref_name)
}

fn validate_head(head: &CapsuleRefHead) -> Result<()> {
    if head.version != REF_HEAD_VERSION
        || !head.ref_name.starts_with("refs/")
        || !valid_ref_name(&head.ref_name)
    {
        return Err(contract_error("ref head identity is invalid"));
    }
    validate_content_hash(
        &head.ref_epoch,
        "ref-head authority epoch",
        "capsule-protocol ref head",
    )?;
    validate_state(&head.committed)?;
    if let Some((nonce, scope)) = &head.direct {
        if nonce.get_version_num() != 7
            || !head.ref_name.starts_with("refs/heads/")
            || head.prepared.is_some()
            || head.committed.oid.is_none()
            || head.committed.transaction_id.is_none()
        {
            return Err(contract_error("invalid direct branch grant"));
        }
        validate_content_hash(scope, "direct grant scope", "capsule-protocol ref head")?;
    }
    if let Some(prepared) = &head.prepared {
        validate_content_hash(
            &prepared.activation_id,
            "prepared activation id",
            "capsule-protocol ref head",
        )?;
        validate_state(&prepared.state)?;
        if prepared.state.transaction_id.is_none()
            || prepared.state.transaction_id == head.committed.transaction_id
        {
            return Err(contract_error(
                "prepared ref-head state must name a new transaction",
            ));
        }
    }
    Ok(())
}

fn validate_state(state: &CapsuleRefState) -> Result<()> {
    if state.oid.is_none() && state.peeled_oid.is_some() {
        return Err(contract_error(
            "deleted ref state cannot retain a peeled OID",
        ));
    }
    for oid in [&state.oid, &state.peeled_oid].into_iter().flatten() {
        validate_sha1(oid, "ref-head object id", "capsule-protocol ref head")?;
    }
    if let Some(transaction_id) = &state.transaction_id {
        validate_content_hash(
            transaction_id,
            "ref-head transaction id",
            "capsule-protocol ref head",
        )?;
    }
    if let Some(transaction_id) = &state.checkpoint_transaction_id {
        validate_content_hash(
            transaction_id,
            "ref-head checkpoint transaction id",
            "capsule-protocol ref head",
        )?;
    }
    if state.frontier.len() > MAX_CAPSULE_REF_FRONTIER {
        return Err(contract_error(
            "ref-head capsule frontier exceeds its bound",
        ));
    }
    if state.transaction_id.is_none() != state.frontier.is_empty() {
        return Err(contract_error(
            "ref-head transaction and capsule frontier must be present together",
        ));
    }
    let mut transactions = std::collections::BTreeSet::new();
    for pointer in &state.frontier {
        // Reconstructing the pointer would hide a stored count that disagrees
        // with its transaction inventory, including in prepared ref state.
        validate_capsule_pointer(pointer)?;
        for transaction_id in pointer.transaction_ids() {
            if !transactions.insert(transaction_id) {
                return Err(contract_error(
                    "ref-head capsule frontier repeats a transaction",
                ));
            }
        }
    }
    state.validate_link()?;
    if state.transaction_id.as_deref()
        != state
            .frontier
            .last()
            .and_then(|pointer| pointer.transaction_ids().last())
            .map(String::as_str)
    {
        return Err(contract_error(
            "ref-head position must match its newest capsule transaction",
        ));
    }
    Ok(())
}

fn as_corruption(error: MetadataError) -> MetadataError {
    corrupt(error.to_string())
}

fn corrupt(reason: impl Into<String>) -> MetadataError {
    MetadataError::CorruptObject {
        path: "capsule-protocol ref head".to_owned(),
        reason: reason.into(),
    }
}

fn contract_error(reason: impl Into<String>) -> MetadataError {
    MetadataError::CapsuleContract {
        record: "ref head",
        reason: reason.into(),
    }
}

#[cfg(test)]
mod tests;
