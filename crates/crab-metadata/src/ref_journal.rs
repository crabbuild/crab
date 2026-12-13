//! Atomic multi-ref publication without a repository-wide mutable pointer.

use std::collections::{BTreeMap, BTreeSet};

use bytes::Bytes;
use crab_storage::{ETag, StorageError, Store, StoreLayout};
use futures_util::{StreamExt, TryStreamExt};
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::error::{MetadataError, Result};
use crate::manifests::{Manifest, PackManifestEntry, validate_pack_manifest_entry};
use crate::validation::{corrupt_object, validate_content_hash, validate_sha1};

const REF_JOURNAL_VERSION: u32 = 1;
const MAX_REF_HEADS: usize = 1_000_000;
const MAX_ACTIVE_TRANSACTIONS: usize = 1_000_000;
const REF_JOURNAL_READ_CONCURRENCY: usize = 32;
const REF_JOURNAL_MARKER_RETRY_POLICY: crab_storage::RetryPolicy = crab_storage::RetryPolicy {
    max_attempts: 1,
    base: std::time::Duration::ZERO,
    cap: std::time::Duration::ZERO,
};
const REF_JOURNAL_MARKER_OPERATION_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(10);

#[cfg(test)]
#[path = "ref_journal_commit_tests.rs"]
mod commit_tests;

/// One expected-old ref edit committed by a journal transaction.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RefJournalEdit {
    pub ref_name: String,
    pub old_oid: Option<String>,
    pub new_oid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peeled_oid: Option<String>,
    /// Holder of the ref lease that this committed edit makes releasable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lock_holder: Option<String>,
    /// Immutable closure delta required to publish visibility for `new_oid`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visibility_evidence_hash: Option<String>,
}

/// Immutable data published atomically by one push.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RefJournalTransaction {
    pub version: u32,
    /// Visible parent transaction for every edited ref.
    pub parents: BTreeMap<String, Option<String>>,
    /// Ref edits sorted by canonical ref name.
    pub edits: Vec<RefJournalEdit>,
    /// HEAD replacement only when this transaction retargets HEAD.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    /// New immutable Git packs made reachable by these edits.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub packs: Vec<PackManifestEntry>,
    /// New immutable shard hashes made reachable by these edits.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shards: Vec<String>,
}

impl RefJournalTransaction {
    /// Builds and validates one canonical transaction body.
    pub fn new(
        parents: BTreeMap<String, Option<String>>,
        mut edits: Vec<RefJournalEdit>,
        head: Option<String>,
        mut packs: Vec<PackManifestEntry>,
        mut shards: Vec<String>,
    ) -> Result<Self> {
        edits.sort_unstable_by(|left, right| left.ref_name.cmp(&right.ref_name));
        packs.sort_unstable_by(|left, right| left.pack_id.cmp(&right.pack_id));
        shards.sort_unstable();
        let transaction = Self {
            version: REF_JOURNAL_VERSION,
            parents,
            edits,
            head,
            packs,
            shards,
        };
        validate_transaction(&transaction)?;
        Ok(transaction)
    }

    /// Returns the Blake3 identity of the canonical JSON body.
    pub fn id(&self) -> Result<String> {
        Ok(blake3::hash(&serialize(self)?).to_hex().to_string())
    }
}

/// Mutable pointer for one ref. Prepared state is invisible until its marker exists.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RefJournalHead {
    pub version: u32,
    pub ref_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub committed_transaction: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prepared_transaction: Option<String>,
}

impl RefJournalHead {
    fn empty(ref_name: &str) -> Self {
        Self {
            version: REF_JOURNAL_VERSION,
            ref_name: ref_name.to_owned(),
            committed_transaction: None,
            prepared_transaction: None,
        }
    }
}

/// Head body, CAS token, and currently visible transaction observed together.
#[derive(Debug, Clone)]
pub struct RefJournalHeadSnapshot {
    pub head: RefJournalHead,
    pub etag: Option<ETag>,
    pub visible_transaction: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct RefJournalActiveMarker {
    version: u32,
    transaction_id: String,
}

/// Result of an atomic journal commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefJournalCommitResult {
    pub transaction_id: String,
    pub edited_refs: usize,
}

/// Journal positions already folded into one immutable manifest state.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RefJournalFrontier {
    pub version: u32,
    pub manifest_git_validation_digest: String,
    pub heads: BTreeMap<String, String>,
}

/// Fully materialized repository state after applying committed ref transactions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RefJournalSnapshot {
    pub refs: BTreeMap<String, String>,
    pub peeled_refs: BTreeMap<String, String>,
    pub head: String,
    pub packs: Vec<PackManifestEntry>,
    pub shards: Vec<String>,
    /// Canonically ordered transaction identities included in this view.
    pub transactions: Vec<String>,
    /// Ref edits in the same canonical transaction order.
    pub ordered_edits: Vec<RefJournalEdit>,
    /// Visible per-ref journal positions used to publish a compaction frontier.
    pub visible_heads: BTreeMap<String, String>,
    /// Digest binding the base manifest and ordered transaction set.
    pub state_digest: String,
}

/// Hash a canonical ref name for its mutable head key.
#[must_use]
pub fn ref_name_hash(ref_name: &str) -> String {
    blake3::hash(ref_name.as_bytes()).to_hex().to_string()
}

/// Read one ref head and resolve prepared state through its immutable marker.
pub async fn read_ref_head(
    store: &Store,
    router: &StoreLayout<Store>,
    ref_name: &str,
) -> Result<RefJournalHeadSnapshot> {
    validate_ref_name(ref_name, "ref journal head")?;
    let path = router.ref_journal_head_path(&ref_name_hash(ref_name));
    match store.get_with_etag(&path).await {
        Ok((body, etag)) => {
            let head: RefJournalHead =
                serde_json::from_slice(&body).map_err(|error| MetadataError::CorruptObject {
                    path: path.to_string(),
                    reason: format!("invalid ref journal head JSON: {error}"),
                })?;
            validate_head(&head, ref_name, path.as_ref())?;
            let visible_transaction = visible_transaction(store, router, &head).await?;
            Ok(RefJournalHeadSnapshot {
                head,
                etag: Some(etag),
                visible_transaction,
            })
        }
        Err(StorageError::NotFound { .. }) => Ok(RefJournalHeadSnapshot {
            head: RefJournalHead::empty(ref_name),
            etag: None,
            visible_transaction: None,
        }),
        Err(source) => Err(source.into()),
    }
}

/// Commit one transaction after callers hold every edited ref lock.
///
/// Each head first points at invisible prepared state. The immutable commit
/// marker makes every edit visible together; later head promotion is cleanup.
/// A failed marker write is confirmed by bounded exact readback or by an exact
/// immutable compaction-frontier ancestry proof. Otherwise
/// `RefJournalCommitUncertain` retains its identity and both failures.
/// Cancellation before the marker rolls back prepared heads; after attempting
/// the marker, the operation finishes outcome recovery and returns its result.
pub async fn commit_ref_transaction(
    store: &Store,
    router: &StoreLayout<Store>,
    transaction: &RefJournalTransaction,
    expected_heads: &[RefJournalHeadSnapshot],
    cancelled: impl Fn() -> bool + Sync,
) -> Result<RefJournalCommitResult> {
    commit_ref_transaction_inner(store, router, transaction, expected_heads, None, &cancelled).await
}

/// Commit one transaction with durable attribution to a mirror plan.
pub async fn commit_ref_transaction_for_plan(
    store: &Store,
    router: &StoreLayout<Store>,
    transaction: &RefJournalTransaction,
    expected_heads: &[RefJournalHeadSnapshot],
    plan_id: &str,
    cancelled: impl Fn() -> bool + Sync,
) -> Result<RefJournalCommitResult> {
    commit_ref_transaction_inner(
        store,
        router,
        transaction,
        expected_heads,
        Some(plan_id),
        &cancelled,
    )
    .await
}

async fn commit_ref_transaction_inner(
    store: &Store,
    router: &StoreLayout<Store>,
    transaction: &RefJournalTransaction,
    expected_heads: &[RefJournalHeadSnapshot],
    plan_id: Option<&str>,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<RefJournalCommitResult> {
    validate_transaction(transaction)?;
    validate_expected_heads(transaction, expected_heads)?;
    if cancelled() {
        return Err(MetadataError::RefJournalCancelled);
    }
    let transaction_id = transaction.id()?;
    let transaction_path = router.ref_journal_transaction_path(&transaction_id);
    store
        .put_exact(&transaction_path, Bytes::from(serialize(transaction)?))
        .await?;

    let mut prepared = Vec::with_capacity(expected_heads.len());
    for expected in expected_heads {
        if cancelled() {
            rollback_prepared_heads(store, router, &prepared).await;
            return Err(MetadataError::RefJournalCancelled);
        }
        match prepare_head(store, router, expected, &transaction_id).await {
            Ok(snapshot) => prepared.push((expected, snapshot)),
            Err(error) => {
                rollback_prepared_heads(store, router, &prepared).await;
                return Err(error);
            }
        }
    }

    let intent = if let Some(plan_id) = plan_id {
        match crate::plan_receipt::prepare_ref_journal_plan_intent(
            store,
            router,
            plan_id,
            transaction,
        )
        .await
        {
            Ok(intent) => Some(intent),
            Err(error) => {
                rollback_prepared_heads(store, router, &prepared).await;
                return Err(error);
            }
        }
    } else {
        None
    };

    let marker = RefJournalActiveMarker {
        version: REF_JOURNAL_VERSION,
        transaction_id: transaction_id.clone(),
    };
    let marker_path = router.ref_journal_active_path(&transaction_id);
    let marker_body = Bytes::from(serialize(&marker)?);
    // The marker is the visibility boundary. A failed write is resolved by
    // exact readback below, so retrying it at the broad transport budget can
    // stall commit recovery while the provider's outcome is still unknown.
    let marker_store = store.with_retry_policy(REF_JOURNAL_MARKER_RETRY_POLICY);
    if cancelled() {
        rollback_prepared_heads(store, router, &prepared).await;
        return Err(MetadataError::RefJournalCancelled);
    }
    // After attempting the marker, cancellation cannot prove rejection. Finish
    // outcome recovery and promotion under the same rule as a lost write reply.
    if let Err(source) = marker_store
        .put_exact_with_timeout(
            &marker_path,
            marker_body.clone(),
            REF_JOURNAL_MARKER_OPERATION_TIMEOUT,
        )
        .await
    {
        // A lost write response is not a rejected transaction. Confirm only
        // exact marker bytes or exact compacted ancestry; current refs are not
        // proof. Never roll back prepared heads after attempting commit.
        let verification = match marker_store
            .get_with_etag_bounded_with_timeout(
                &marker_path,
                marker_body.len() as u64,
                REF_JOURNAL_MARKER_OPERATION_TIMEOUT,
            )
            .await
        {
            Ok((body, _)) if body == marker_body => Ok(()),
            Ok(_) => Err(Some(StorageError::CorruptObject {
                path: marker_path.to_string(),
                reason: "commit marker differs from the submitted transaction".to_owned(),
            })),
            Err(StorageError::NotFound { .. }) => {
                match transaction_is_compacted(store, router, &transaction_id, transaction).await {
                    Ok(true) => Ok(()),
                    Ok(false) => Err(None),
                    Err(error) => {
                        warn!(
                            %transaction_id,
                            %error,
                            "could not verify ref transaction through the compaction frontier"
                        );
                        Err(None)
                    }
                }
            }
            Err(error) => Err(Some(error)),
        };
        if let Err(verification) = verification {
            return Err(MetadataError::RefJournalCommitUncertain {
                transaction_id,
                source: Box::new(source),
                verification: verification.map(Box::new),
            });
        }
    }

    if let Some(intent) = &intent
        && let Err(error) = crate::plan_receipt::publish_plan_receipt(store, router, intent).await
    {
        // The active marker already committed the ref batch. A later replay
        // resolves the retained intent instead of treating this as failure.
        warn!(
            plan_id = %intent.plan_id,
            %transaction_id,
            %error,
            "committed mirror plan terminal receipt needs read-back repair"
        );
    }

    for (_, prepared_head) in prepared {
        if let Err(error) = promote_head(store, router, prepared_head, &transaction_id).await {
            // The marker is the atomic visibility boundary. Promotion is only
            // bounded read cleanup and must not turn a committed push into an error.
            warn!(
                ref_name = %error.0,
                error = %error.1,
                "committed ref journal head promotion needs repair"
            );
        }
    }

    Ok(RefJournalCommitResult {
        transaction_id,
        edited_refs: expected_heads.len(),
    })
}

/// Read and verify an immutable transaction by identity.
pub async fn read_transaction(
    store: &Store,
    router: &StoreLayout<Store>,
    transaction_id: &str,
) -> Result<RefJournalTransaction> {
    validate_content_hash(
        transaction_id,
        "ref journal transaction id",
        "ref journal transaction",
    )?;
    let path = router.ref_journal_transaction_path(transaction_id);
    let (body, _) = store.get_with_etag(&path).await?;
    if blake3::hash(&body).to_hex().as_str() != transaction_id {
        return Err(corrupt_object(
            path.as_ref(),
            "ref journal transaction body does not match its identity",
        ));
    }
    let transaction: RefJournalTransaction =
        serde_json::from_slice(&body).map_err(|error| MetadataError::CorruptObject {
            path: path.to_string(),
            reason: format!("invalid ref journal transaction JSON: {error}"),
        })?;
    validate_transaction(&transaction)?;
    Ok(transaction)
}

/// List every ref head with a hard repository cardinality bound.
pub async fn list_ref_heads(
    store: &Store,
    router: &StoreLayout<Store>,
) -> Result<Vec<RefJournalHeadSnapshot>> {
    let prefix = router.ref_journal_heads_prefix();
    let objects = store
        .list_prefix_bounded(&prefix, MAX_REF_HEADS)
        .await?
        .ok_or_else(|| MetadataError::Internal("ref journal head limit exceeded".to_owned()))?;
    let mut heads = Vec::with_capacity(objects.len());
    for object in objects {
        let (body, etag) = store.get_with_etag(&object.location).await?;
        let head: RefJournalHead =
            serde_json::from_slice(&body).map_err(|error| MetadataError::CorruptObject {
                path: object.location.to_string(),
                reason: format!("invalid ref journal head JSON: {error}"),
            })?;
        validate_head(&head, &head.ref_name, object.location.as_ref())?;
        let expected_path = router.ref_journal_head_path(&ref_name_hash(&head.ref_name));
        if expected_path != object.location {
            return Err(corrupt_object(
                object.location.as_ref(),
                "ref journal head key does not match its ref name",
            ));
        }
        let visible_transaction = visible_transaction(store, router, &head).await?;
        heads.push(RefJournalHeadSnapshot {
            head,
            etag: Some(etag),
            visible_transaction,
        });
    }
    heads.sort_unstable_by(|left, right| left.head.ref_name.cmp(&right.head.ref_name));
    Ok(heads)
}

/// List transaction identities visible at one repository read's linearization point.
pub async fn list_active_transactions(
    store: &Store,
    router: &StoreLayout<Store>,
) -> Result<BTreeSet<String>> {
    let prefix = router.ref_journal_active_prefix();
    let objects = store
        .list_prefix_bounded(&prefix, MAX_ACTIVE_TRANSACTIONS)
        .await?
        .ok_or_else(|| {
            MetadataError::Internal("active ref transaction limit exceeded".to_owned())
        })?;
    let prefix = format!("{prefix}/");
    objects
        .into_iter()
        .map(|object| {
            let transaction_id = object
                .location
                .as_ref()
                .strip_prefix(&prefix)
                .and_then(|name| name.strip_suffix(".json"))
                .ok_or_else(|| {
                    corrupt_object(
                        object.location.as_ref(),
                        "active ref transaction key has an invalid shape",
                    )
                })?;
            validate_content_hash(
                transaction_id,
                "active ref transaction id",
                object.location.as_ref(),
            )?;
            Ok(transaction_id.to_owned())
        })
        .collect()
}

/// Return whether a committed transaction's active marker still exists.
///
/// Compaction normally removes the marker after its manifest CAS. It may be
/// retained when ref-head promotion still needs repair.
pub async fn transaction_is_active(
    store: &Store,
    router: &StoreLayout<Store>,
    transaction_id: &str,
) -> Result<bool> {
    validate_content_hash(
        transaction_id,
        "ref journal transaction id",
        "ref journal active marker",
    )?;
    active_marker_exists(store, router, transaction_id).await
}

async fn transaction_is_compacted(
    store: &Store,
    router: &StoreLayout<Store>,
    transaction_id: &str,
    transaction: &RefJournalTransaction,
) -> Result<bool> {
    let (manifest, _) = crate::manifest_store::read_manifest(store, router).await?;
    let Some(frontier) = read_ref_journal_frontier(store, router, &manifest).await? else {
        return Ok(false);
    };
    for edit in &transaction.edits {
        let Some(mut current) = frontier.heads.get(&edit.ref_name).cloned() else {
            return Ok(false);
        };
        let mut visited = BTreeSet::new();
        loop {
            if current == transaction_id {
                break;
            }
            if !visited.insert(current.clone()) || visited.len() > MAX_REF_HEADS {
                return Err(corrupt_object(
                    router
                        .ref_journal_frontier_path(&manifest.git_validation_digest)
                        .as_ref(),
                    "ref journal frontier ancestry is cyclic or exceeds its bound",
                ));
            }
            let ancestor = read_transaction(store, router, &current).await?;
            let Some(parent) = ancestor.parents.get(&edit.ref_name).cloned().flatten() else {
                return Ok(false);
            };
            current = parent;
        }
    }
    Ok(true)
}

/// Repair compacted head promotion before removing its visibility marker.
pub async fn cleanup_compacted_transactions(
    store: &Store,
    router: &StoreLayout<Store>,
    transaction_ids: &[String],
) {
    for transaction_id in transaction_ids {
        let transaction = match read_transaction(store, router, transaction_id).await {
            Ok(transaction) => transaction,
            Err(error) => {
                warn!(%transaction_id, %error, "retaining compacted ref transaction marker");
                continue;
            }
        };
        let mut promotion_pending = false;
        for edit in &transaction.edits {
            match read_ref_head(store, router, &edit.ref_name).await {
                Ok(head) => {
                    if head.head.prepared_transaction.as_deref() == Some(transaction_id)
                        && let Err(error) = promote_head(store, router, head, transaction_id).await
                    {
                        warn!(
                            %transaction_id,
                            ref_name = %error.0,
                            error = %error.1,
                            "retaining compacted ref transaction marker after head promotion failure"
                        );
                        promotion_pending = true;
                    }
                }
                Err(error) => {
                    warn!(%transaction_id, ref_name = %edit.ref_name, %error, "retaining compacted ref transaction marker");
                    promotion_pending = true;
                    break;
                }
            }
        }
        if promotion_pending {
            continue;
        }
        let path = router.ref_journal_active_path(transaction_id);
        if let Err(error) = store.delete(&path).await
            && !matches!(error, StorageError::NotFound { .. })
        {
            warn!(%transaction_id, %error, "failed to clean compacted ref transaction marker");
        }
    }
}

/// Publish the immutable frontier before its matching compacted manifest CAS.
pub async fn write_ref_journal_frontier(
    store: &Store,
    router: &StoreLayout<Store>,
    manifest: &Manifest,
    heads: &BTreeMap<String, String>,
) -> Result<()> {
    let frontier = RefJournalFrontier {
        version: REF_JOURNAL_VERSION,
        manifest_git_validation_digest: manifest.git_validation_digest.clone(),
        heads: heads.clone(),
    };
    validate_frontier(&frontier, manifest)?;
    store
        .put_exact(
            &router.ref_journal_frontier_path(&manifest.git_validation_digest),
            Bytes::from(serialize(&frontier)?),
        )
        .await?;
    Ok(())
}

/// Materialize one coherent repository view from the compacted manifest plus
/// the active transactions captured before reading that manifest.
pub async fn materialize_ref_journal(
    store: &Store,
    router: &StoreLayout<Store>,
    base: &Manifest,
    base_packs: &[PackManifestEntry],
    base_shards: &[String],
    active_transactions: &BTreeSet<String>,
) -> Result<RefJournalSnapshot> {
    let frontier = read_ref_journal_frontier(store, router, base).await?;
    let compacted = frontier
        .as_ref()
        .map(|value| value.heads.values().cloned().collect::<BTreeSet<_>>())
        .unwrap_or_default();
    let mut visible_heads = frontier
        .as_ref()
        .map(|value| value.heads.clone())
        .unwrap_or_default();
    let mut pending = active_transactions
        .iter()
        .filter(|transaction| !compacted.contains(*transaction))
        .cloned()
        .collect::<BTreeSet<_>>();
    let mut transactions = BTreeMap::new();
    while let Some(first_transaction_id) = pending.pop_first() {
        let mut batch = vec![first_transaction_id];
        while batch.len() < REF_JOURNAL_READ_CONCURRENCY {
            let Some(transaction_id) = pending.pop_first() else {
                break;
            };
            batch.push(transaction_id);
        }
        let loaded = futures_util::stream::iter(batch.into_iter().map(|transaction_id| async {
            let transaction = read_transaction(store, router, &transaction_id).await?;
            Ok::<_, MetadataError>((transaction_id, transaction))
        }))
        .buffer_unordered(REF_JOURNAL_READ_CONCURRENCY)
        .try_collect::<Vec<_>>()
        .await?;
        if transactions.len().saturating_add(loaded.len()) > MAX_REF_HEADS {
            return Err(MetadataError::Internal(
                "ref journal transaction limit exceeded".to_owned(),
            ));
        }
        for (transaction_id, transaction) in &loaded {
            transactions.insert(transaction_id.clone(), transaction.clone());
        }
        for (_transaction_id, transaction) in loaded {
            for parent in transaction.parents.values().flatten() {
                if !transactions.contains_key(parent) && !compacted.contains(parent) {
                    pending.insert(parent.clone());
                }
            }
        }
    }

    let mut order = transaction_order(&transactions)?;
    if !ref_edits_match_base(base, &transactions, &order) && !compacted.is_empty() {
        // Cleanup may retain an older marker after a transient failure. Walk
        // immutable frontier ancestry only on mismatch to prove it was compacted.
        let compacted_ancestors =
            active_frontier_ancestors(store, router, &compacted, &transactions).await?;
        transactions.retain(|transaction_id, _| !compacted_ancestors.contains(transaction_id));
        order = transaction_order(&transactions)?;
    }
    let mut refs = base.refs.clone();
    let mut peeled_refs = base.peeled_refs.clone();
    let mut head = base.head.clone();
    let mut packs = base_packs
        .iter()
        .cloned()
        .map(|pack| (pack.pack_id.clone(), pack))
        .collect::<BTreeMap<_, _>>();
    let mut shards = base_shards.iter().cloned().collect::<BTreeSet<_>>();
    let mut ordered_edits = Vec::new();

    for transaction_id in &order {
        let transaction = transactions.get(transaction_id).ok_or_else(|| {
            MetadataError::Internal("ordered ref journal transaction disappeared".to_owned())
        })?;
        for edit in &transaction.edits {
            if refs.get(&edit.ref_name) != edit.old_oid.as_ref() {
                return Err(corrupt_object(
                    router.ref_journal_transaction_path(transaction_id).as_ref(),
                    "ref journal edit old OID does not match its parent state",
                ));
            }
            match &edit.new_oid {
                Some(oid) => {
                    refs.insert(edit.ref_name.clone(), oid.clone());
                    match &edit.peeled_oid {
                        Some(peeled) => {
                            peeled_refs.insert(edit.ref_name.clone(), peeled.clone());
                        }
                        None => {
                            peeled_refs.remove(&edit.ref_name);
                        }
                    }
                }
                None => {
                    refs.remove(&edit.ref_name);
                    peeled_refs.remove(&edit.ref_name);
                }
            }
            visible_heads.insert(edit.ref_name.clone(), transaction_id.clone());
            ordered_edits.push(edit.clone());
        }
        if let Some(next_head) = &transaction.head {
            head.clone_from(next_head);
        }
        for pack in &transaction.packs {
            match packs.get(&pack.pack_id) {
                Some(existing) if existing != pack => {
                    return Err(corrupt_object(
                        router.ref_journal_transaction_path(transaction_id).as_ref(),
                        "ref journal pack identity has conflicting metadata",
                    ));
                }
                Some(_) => {}
                None => {
                    packs.insert(pack.pack_id.clone(), pack.clone());
                }
            }
        }
        shards.extend(transaction.shards.iter().cloned());
    }
    // Journal replay preserves unborn branch HEADs just like manifest validation.
    if !refs.is_empty() && !refs.contains_key(&head) && !head.starts_with("refs/heads/") {
        return Err(corrupt_object(
            router.ref_journal_heads_prefix().as_ref(),
            "materialized ref journal HEAD does not resolve",
        ));
    }

    let mut hasher = blake3::Hasher::new();
    hasher.update(b"crab ref journal state v1\0");
    hasher.update(base.git_validation_digest.as_bytes());
    for transaction_id in &order {
        hasher.update(transaction_id.as_bytes());
    }
    Ok(RefJournalSnapshot {
        refs,
        peeled_refs,
        head,
        packs: packs.into_values().collect(),
        shards: shards.into_iter().collect(),
        transactions: order,
        ordered_edits,
        visible_heads,
        state_digest: hasher.finalize().to_hex().to_string(),
    })
}

fn ref_edits_match_base(
    base: &Manifest,
    transactions: &BTreeMap<String, RefJournalTransaction>,
    order: &[String],
) -> bool {
    let mut refs = base.refs.clone();
    for transaction_id in order {
        let Some(transaction) = transactions.get(transaction_id) else {
            return false;
        };
        for edit in &transaction.edits {
            if refs.get(&edit.ref_name) != edit.old_oid.as_ref() {
                return false;
            }
            match &edit.new_oid {
                Some(oid) => {
                    refs.insert(edit.ref_name.clone(), oid.clone());
                }
                None => {
                    refs.remove(&edit.ref_name);
                }
            }
        }
    }
    true
}

async fn active_frontier_ancestors(
    store: &Store,
    router: &StoreLayout<Store>,
    frontier_transactions: &BTreeSet<String>,
    active_transactions: &BTreeMap<String, RefJournalTransaction>,
) -> Result<BTreeSet<String>> {
    let mut pending = frontier_transactions.clone();
    let mut visited = BTreeSet::new();
    let mut compacted = BTreeSet::new();
    while let Some(transaction_id) = pending.pop_first() {
        if !visited.insert(transaction_id.clone()) {
            continue;
        }
        if visited.len() > MAX_REF_HEADS {
            return Err(MetadataError::Internal(
                "ref journal frontier ancestry limit exceeded".to_owned(),
            ));
        }
        let transaction = match active_transactions.get(&transaction_id) {
            Some(transaction) => transaction.clone(),
            None => read_transaction(store, router, &transaction_id).await?,
        };
        if active_transactions.contains_key(&transaction_id) {
            compacted.insert(transaction_id);
        }
        pending.extend(transaction.parents.into_values().flatten());
    }
    Ok(compacted)
}

pub(crate) async fn read_ref_journal_frontier(
    store: &Store,
    router: &StoreLayout<Store>,
    manifest: &Manifest,
) -> Result<Option<RefJournalFrontier>> {
    let path = router.ref_journal_frontier_path(&manifest.git_validation_digest);
    let body = match store.get_with_etag(&path).await {
        Ok((body, _)) => body,
        Err(StorageError::NotFound { .. }) => return Ok(None),
        Err(source) => return Err(source.into()),
    };
    let frontier: RefJournalFrontier =
        serde_json::from_slice(&body).map_err(|error| MetadataError::CorruptObject {
            path: path.to_string(),
            reason: format!("invalid ref journal frontier JSON: {error}"),
        })?;
    validate_frontier(&frontier, manifest)?;
    Ok(Some(frontier))
}

fn transaction_order(
    transactions: &BTreeMap<String, RefJournalTransaction>,
) -> Result<Vec<String>> {
    let mut indegree = transactions
        .keys()
        .map(|transaction_id| (transaction_id.clone(), 0_usize))
        .collect::<BTreeMap<_, _>>();
    let mut children: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (transaction_id, transaction) in transactions {
        let parents = transaction
            .parents
            .values()
            .flatten()
            .filter(|parent| transactions.contains_key(*parent))
            .collect::<BTreeSet<_>>();
        indegree.insert(transaction_id.clone(), parents.len());
        for parent in parents {
            children
                .entry(parent.clone())
                .or_default()
                .push(transaction_id.clone());
        }
    }
    let mut ready = indegree
        .iter()
        .filter_map(|(transaction_id, degree)| (*degree == 0).then_some(transaction_id.clone()))
        .collect::<BTreeSet<_>>();
    let mut order = Vec::with_capacity(transactions.len());
    while let Some(transaction_id) = ready.pop_first() {
        order.push(transaction_id.clone());
        for child in children.get(&transaction_id).into_iter().flatten() {
            let degree = indegree.get_mut(child).ok_or_else(|| {
                MetadataError::Internal("ref journal child disappeared".to_owned())
            })?;
            *degree = degree.checked_sub(1).ok_or_else(|| {
                MetadataError::Internal("ref journal indegree underflow".to_owned())
            })?;
            if *degree == 0 {
                ready.insert(child.clone());
            }
        }
    }
    if order.len() != transactions.len() {
        return Err(corrupt_object(
            "ref journal transactions",
            "ref journal transaction parent graph contains a cycle",
        ));
    }
    Ok(order)
}

async fn prepare_head(
    store: &Store,
    router: &StoreLayout<Store>,
    expected: &RefJournalHeadSnapshot,
    transaction_id: &str,
) -> Result<RefJournalHeadSnapshot> {
    let mut next = expected.head.clone();
    next.committed_transaction = expected.visible_transaction.clone();
    next.prepared_transaction = Some(transaction_id.to_owned());
    let path = router.ref_journal_head_path(&ref_name_hash(&next.ref_name));
    let body = Bytes::from(serialize(&next)?);
    let etag = match &expected.etag {
        Some(etag) => store.update(&path, body, etag.clone()).await?,
        None => store.create_strict_with_etag(&path, body).await?,
    };
    Ok(RefJournalHeadSnapshot {
        head: next,
        etag: Some(etag),
        visible_transaction: expected.visible_transaction.clone(),
    })
}

// Preserve the ref name alongside storage failures for rollback diagnostics.
#[allow(clippy::result_large_err)]
async fn promote_head(
    store: &Store,
    router: &StoreLayout<Store>,
    mut prepared: RefJournalHeadSnapshot,
    transaction_id: &str,
) -> std::result::Result<(), (String, StorageError)> {
    prepared.head.committed_transaction = Some(transaction_id.to_owned());
    prepared.head.prepared_transaction = None;
    let path = router.ref_journal_head_path(&ref_name_hash(&prepared.head.ref_name));
    let body = serialize(&prepared.head)
        .map(Bytes::from)
        .map_err(|error| {
            (
                prepared.head.ref_name.clone(),
                StorageError::Internal(error.to_string()),
            )
        })?;
    let etag = prepared.etag.ok_or_else(|| {
        (
            prepared.head.ref_name.clone(),
            StorageError::Internal("prepared ref head lost its CAS token".to_owned()),
        )
    })?;
    store
        .update(&path, body, etag)
        .await
        .map(|_| ())
        .map_err(|error| (prepared.head.ref_name, error))
}

async fn rollback_prepared_heads(
    store: &Store,
    router: &StoreLayout<Store>,
    prepared: &[(&RefJournalHeadSnapshot, RefJournalHeadSnapshot)],
) {
    for (original, written) in prepared.iter().rev() {
        let path = router.ref_journal_head_path(&ref_name_hash(&original.head.ref_name));
        // Restore new heads to the existing empty-head shape, not absence.
        // Ownership may have moved while another ref failed preparation;
        // unconditional deletion would erase the successor's committed head.
        let result = match &written.etag {
            Some(written_etag) => match serialize(&original.head) {
                Ok(body) => store
                    .update(&path, Bytes::from(body), written_etag.clone())
                    .await
                    .map(|_| ())
                    .map_err(MetadataError::from),
                Err(error) => Err(error),
            },
            None => Ok(()),
        };
        if let Err(error) = result {
            warn!(ref_name = %original.head.ref_name, %error, "failed to roll back uncommitted ref journal head");
        }
    }
}

async fn visible_transaction(
    store: &Store,
    router: &StoreLayout<Store>,
    head: &RefJournalHead,
) -> Result<Option<String>> {
    let Some(prepared) = head.prepared_transaction.as_deref() else {
        return Ok(head.committed_transaction.clone());
    };
    if active_marker_exists(store, router, prepared).await? {
        Ok(Some(prepared.to_owned()))
    } else {
        Ok(head.committed_transaction.clone())
    }
}

async fn active_marker_exists(
    store: &Store,
    router: &StoreLayout<Store>,
    transaction_id: &str,
) -> Result<bool> {
    match store
        .head(&router.ref_journal_active_path(transaction_id))
        .await
    {
        Ok(_) => Ok(true),
        Err(StorageError::NotFound { .. }) => Ok(false),
        Err(source) => Err(source.into()),
    }
}

fn validate_expected_heads(
    transaction: &RefJournalTransaction,
    expected_heads: &[RefJournalHeadSnapshot],
) -> Result<()> {
    if expected_heads.len() != transaction.edits.len() {
        return Err(MetadataError::Internal(
            "ref journal transaction and head counts differ".to_owned(),
        ));
    }
    for (edit, expected) in transaction.edits.iter().zip(expected_heads) {
        if edit.ref_name != expected.head.ref_name
            || transaction.parents.get(&edit.ref_name) != Some(&expected.visible_transaction)
        {
            return Err(MetadataError::Internal(format!(
                "ref journal head for {} changed before commit",
                edit.ref_name
            )));
        }
    }
    Ok(())
}

fn validate_transaction(transaction: &RefJournalTransaction) -> Result<()> {
    if transaction.version != REF_JOURNAL_VERSION || transaction.edits.is_empty() {
        return Err(corrupt_object(
            "ref journal transaction",
            "transaction version or edit set is invalid",
        ));
    }
    let mut names = BTreeSet::new();
    let mut previous = None;
    for edit in &transaction.edits {
        validate_ref_name(&edit.ref_name, "ref journal transaction")?;
        if !names.insert(edit.ref_name.as_str())
            || previous.is_some_and(|name| name >= edit.ref_name.as_str())
        {
            return Err(corrupt_object(
                "ref journal transaction",
                "transaction edits must be unique and sorted",
            ));
        }
        previous = Some(edit.ref_name.as_str());
        if edit.old_oid.is_none() && edit.new_oid.is_none() {
            return Err(corrupt_object(
                "ref journal transaction",
                "ref edit cannot keep both old and new OIDs absent",
            ));
        }
        if let Some(oid) = &edit.old_oid {
            validate_sha1(oid, "ref journal old oid", "ref journal transaction")?;
        }
        if let Some(oid) = &edit.new_oid {
            validate_sha1(oid, "ref journal new oid", "ref journal transaction")?;
        }
        if let Some(oid) = &edit.peeled_oid {
            validate_sha1(oid, "ref journal peeled oid", "ref journal transaction")?;
        }
        if let Some(holder) = &edit.lock_holder
            && (holder.is_empty() || holder.len() > 1_024 || holder.chars().any(char::is_control))
        {
            return Err(corrupt_object(
                "ref journal transaction",
                "ref journal lock holder is invalid",
            ));
        }
        if let Some(hash) = &edit.visibility_evidence_hash {
            validate_content_hash(
                hash,
                "ref journal visibility evidence hash",
                "ref journal transaction",
            )?;
        }
        match transaction.parents.get(&edit.ref_name) {
            Some(Some(parent)) => validate_content_hash(
                parent,
                "ref journal parent transaction",
                "ref journal transaction",
            )?,
            Some(None) => {}
            None => {
                return Err(corrupt_object(
                    "ref journal transaction",
                    "transaction is missing an edited ref parent",
                ));
            }
        }
    }
    if transaction.parents.len() != transaction.edits.len() {
        return Err(corrupt_object(
            "ref journal transaction",
            "transaction contains an unedited ref parent",
        ));
    }
    if let Some(head) = &transaction.head {
        validate_ref_name(head, "ref journal HEAD")?;
    }
    for pack in &transaction.packs {
        validate_pack_manifest_entry(pack)?;
    }
    if transaction
        .packs
        .windows(2)
        .any(|pair| pair[0].pack_id >= pair[1].pack_id)
    {
        return Err(corrupt_object(
            "ref journal transaction",
            "transaction packs must be unique and sorted",
        ));
    }
    for shard in &transaction.shards {
        validate_content_hash(shard, "ref journal shard hash", "ref journal transaction")?;
    }
    if transaction.shards.windows(2).any(|pair| pair[0] >= pair[1]) {
        return Err(corrupt_object(
            "ref journal transaction",
            "transaction shards must be unique and sorted",
        ));
    }
    Ok(())
}

fn validate_head(head: &RefJournalHead, ref_name: &str, path: &str) -> Result<()> {
    if head.version != REF_JOURNAL_VERSION || head.ref_name != ref_name {
        return Err(corrupt_object(path, "ref journal head identity is invalid"));
    }
    validate_ref_name(&head.ref_name, path)?;
    for transaction in [
        head.committed_transaction.as_deref(),
        head.prepared_transaction.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        validate_content_hash(transaction, "ref journal head transaction", path)?;
    }
    Ok(())
}

fn validate_frontier(frontier: &RefJournalFrontier, manifest: &Manifest) -> Result<()> {
    if frontier.version != REF_JOURNAL_VERSION
        || frontier.manifest_git_validation_digest != manifest.git_validation_digest
    {
        return Err(corrupt_object(
            "ref journal frontier",
            "frontier does not match its compacted manifest",
        ));
    }
    for (ref_name, transaction) in &frontier.heads {
        validate_ref_name(ref_name, "ref journal frontier")?;
        validate_content_hash(
            transaction,
            "ref journal frontier transaction",
            "ref journal frontier",
        )?;
    }
    Ok(())
}

fn validate_ref_name(ref_name: &str, path: &str) -> Result<()> {
    if !ref_name.starts_with("refs/")
        || ref_name.len() > 1_024
        || ref_name.bytes().any(|byte| byte.is_ascii_control())
    {
        return Err(corrupt_object(path, "ref journal ref name is invalid"));
    }
    Ok(())
}

fn serialize<T: Serialize>(value: &T) -> Result<Vec<u8>> {
    serde_json::to_vec(value)
        .map_err(|error| MetadataError::Internal(format!("ref journal serialize: {error}")))
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "test assertions")]
#[path = "ref_journal_tests.rs"]
mod tests;
