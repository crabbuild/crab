use bytes::Bytes;
use crab_storage::{StorageError, Store, StoreLayout};
use serde::{Deserialize, Serialize};

use crate::error::{MetadataError, Result};
use crate::validation::validate_content_hash;

use super::{CapsuleTransaction, CapsuleTransactionRecord, CapsuleTransactionStatus};

const CAPSULE_PLAN_VERSION: u32 = 1;
// A root names every ref, so its size also bounds the edits of one transaction.
const MAX_CAPSULE_PLAN_BYTES: u64 = super::MAX_ROOT_BYTES;

/// Immutable binding between one reviewed plan and its capsule commit marker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CapsulePlanReceipt {
    version: u32,
    repo_prefix: String,
    plan_id: String,
    activation_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    committed_activation_id: Option<String>,
    transaction: CapsuleTransaction,
}

impl CapsulePlanReceipt {
    #[must_use]
    pub fn plan_id(&self) -> &str {
        &self.plan_id
    }

    #[must_use]
    pub fn activation_id(&self) -> &str {
        &self.activation_id
    }

    /// Return the activation that durably committed the reviewed transaction.
    #[must_use]
    pub fn committed_activation_id(&self) -> &str {
        self.committed_activation_id
            .as_deref()
            .unwrap_or(&self.activation_id)
    }

    #[must_use]
    pub fn transaction(&self) -> &CapsuleTransaction {
        &self.transaction
    }
}

/// Require a plan with no durable capsule publication attempt.
pub async fn ensure_capsule_plan_unattempted(
    store: &Store,
    router: &StoreLayout<Store>,
    plan_id: &str,
) -> Result<()> {
    validate_content_hash(plan_id, "plan id", "capsule publication admission")?;
    // Both immutable keys independently prohibit a fresh attempt. Callers
    // serialize admission against publication of either record.
    let intent_path = router.capsule_plan_intent_path(plan_id);
    let receipt_path = router.capsule_plan_receipt_path(plan_id);
    let (intent, receipt) = futures_util::try_join!(
        read_optional(store, &intent_path),
        read_optional(store, &receipt_path),
    )?;
    for record in intent.iter().chain(receipt.iter()) {
        validate(router.repo_prefix(), record)?;
        if record.plan_id() != plan_id {
            return Err(corrupt(
                "capsule publication admission",
                "plan object key does not match its plan identity",
            ));
        }
    }
    if intent.is_some() || receipt.is_some() {
        return Err(MetadataError::PlanAlreadyAttempted {
            plan_id: plan_id.to_owned(),
        });
    }
    Ok(())
}

/// Bind a plan to one activation without storing anything.
///
/// Call this before a durable decision about the transaction. Recovery stores the same
/// binding, so a decision whose plan cannot be stored would never end.
pub fn bind_capsule_plan(
    router: &StoreLayout<Store>,
    transaction: &CapsuleTransaction,
    activation_id: &str,
) -> Result<CapsulePlanReceipt> {
    let plan_id = transaction.plan_id().ok_or_else(|| {
        corrupt(
            "capsule mirror plan intent",
            "capsule transaction has no mirror plan identity",
        )
    })?;
    let intent = CapsulePlanReceipt {
        version: CAPSULE_PLAN_VERSION,
        repo_prefix: router.repo_prefix().to_owned(),
        plan_id: plan_id.to_owned(),
        activation_id: activation_id.to_owned(),
        committed_activation_id: None,
        transaction: transaction.clone(),
    };
    validate(router.repo_prefix(), &intent)?;
    encode(&intent)?;
    Ok(intent)
}

/// Persist the plan binding before any ref head can become visible.
pub async fn prepare_capsule_plan(
    store: &Store,
    router: &StoreLayout<Store>,
    transaction: &CapsuleTransaction,
    activation_id: &str,
) -> Result<CapsulePlanReceipt> {
    let intent = bind_capsule_plan(router, transaction, activation_id)?;
    let path = router.capsule_plan_intent_path(intent.plan_id());
    write_exact(store, &path, &intent).await?;
    Ok(intent)
}

/// Publish a terminal receipt after the exact activation marker is durable.
pub async fn publish_capsule_plan_receipt(
    store: &Store,
    router: &StoreLayout<Store>,
    intent: &CapsulePlanReceipt,
) -> Result<CapsulePlanReceipt> {
    validate(router.repo_prefix(), intent)?;
    validate_commit(store, router, intent).await?;
    write_exact(
        store,
        &router.capsule_plan_receipt_path(intent.plan_id()),
        intent,
    )
    .await?;
    Ok(intent.clone())
}

/// Publish a terminal receipt when coordinator repair used a fresh activation.
pub async fn publish_capsule_plan_repair_receipt(
    store: &Store,
    router: &StoreLayout<Store>,
    intent: &CapsulePlanReceipt,
    committed_activation_id: &str,
) -> Result<CapsulePlanReceipt> {
    validate(router.repo_prefix(), intent)?;
    validate_content_hash(
        committed_activation_id,
        "committed activation id",
        "capsule mirror plan receipt",
    )?;
    let mut receipt = intent.clone();
    receipt.committed_activation_id = (committed_activation_id != intent.activation_id)
        .then(|| committed_activation_id.to_owned());
    validate_commit(store, router, &receipt).await?;
    write_exact(
        store,
        &router.capsule_plan_receipt_path(receipt.plan_id()),
        &receipt,
    )
    .await?;
    Ok(receipt)
}

/// Read and validate the immutable intent for one attempted capsule plan.
pub async fn read_capsule_plan_intent(
    store: &Store,
    router: &StoreLayout<Store>,
    plan_id: &str,
) -> Result<Option<CapsulePlanReceipt>> {
    read_intent(store, router, plan_id, router.repo_prefix()).await
}

async fn read_intent(
    store: &Store,
    router: &StoreLayout<Store>,
    plan_id: &str,
    repo_prefix: &str,
) -> Result<Option<CapsulePlanReceipt>> {
    validate_content_hash(plan_id, "plan id", "capsule mirror plan intent")?;
    let intent = read_optional(store, &router.capsule_plan_intent_path(plan_id)).await?;
    if let Some(intent) = &intent {
        validate(repo_prefix, intent)?;
        if intent.plan_id() != plan_id || intent.committed_activation_id.is_some() {
            return Err(corrupt(
                "capsule mirror plan intent",
                "intent identity or activation state is invalid",
            ));
        }
    }
    Ok(intent)
}

/// Read historical commitment without repairing markers or terminal receipts.
///
/// Missing or uncommitted evidence returns `None`; current refs never establish
/// an outcome. Corrupt or mismatched durable evidence remains an error.
pub async fn read_capsule_plan_receipt(
    store: &Store,
    router: &StoreLayout<Store>,
    plan_id: &str,
) -> Result<Option<CapsulePlanReceipt>> {
    read_copied_capsule_plan_receipt(store, router, plan_id, router.repo_prefix()).await
}

/// Verify historical commitment after an exact copy to a new placement.
///
/// The original prefix must come from the frozen command, independent of the
/// receipt. Only the destination layout selects keys. Missing or uncommitted
/// evidence returns `None` and no repairs are made in either placement.
pub async fn read_copied_capsule_plan_receipt(
    store: &Store,
    router: &StoreLayout<Store>,
    plan_id: &str,
    original_repo_prefix: &str,
) -> Result<Option<CapsulePlanReceipt>> {
    validate_content_hash(plan_id, "plan id", "capsule plan receipt")?;
    let receipt = match read_optional(store, &router.capsule_plan_receipt_path(plan_id)).await? {
        Some(receipt) => {
            validate(original_repo_prefix, &receipt)?;
            if receipt.plan_id() != plan_id {
                return Err(corrupt(
                    "capsule plan receipt",
                    "object key differs from plan identity",
                ));
            }
            receipt
        }
        None => match read_intent(store, router, plan_id, original_repo_prefix).await? {
            Some(intent) => intent,
            None => return Ok(None),
        },
    };
    Ok(read_committed_record(store, router, &receipt)
        .await?
        .map(|_| receipt))
}

/// Resolve historical commitment and repair a missing terminal receipt.
pub async fn resolve_capsule_plan_receipt(
    store: &Store,
    router: &StoreLayout<Store>,
    plan_id: &str,
) -> Result<Option<CapsulePlanReceipt>> {
    validate_content_hash(plan_id, "plan id", "capsule mirror plan receipt")?;
    if let Some(receipt) = read_optional(store, &router.capsule_plan_receipt_path(plan_id)).await? {
        validate(router.repo_prefix(), &receipt)?;
        if receipt.plan_id() != plan_id {
            return Err(corrupt(
                "capsule mirror plan receipt",
                "terminal key does not match its plan identity",
            ));
        }
        validate_commit(store, router, &receipt).await?;
        return Ok(Some(receipt));
    }
    let Some(intent) = read_optional(store, &router.capsule_plan_intent_path(plan_id)).await?
    else {
        return Ok(None);
    };
    validate(router.repo_prefix(), &intent)?;
    if intent.plan_id() != plan_id || !commit_is_visible(store, router, &intent).await? {
        return Ok(None);
    }
    // The intent and immutable marker were verified together above.
    // Publish the terminal copy without resolving the same activation again.
    write_exact(store, &router.capsule_plan_receipt_path(plan_id), &intent).await?;
    Ok(Some(intent))
}

async fn validate_commit(
    store: &Store,
    router: &StoreLayout<Store>,
    receipt: &CapsulePlanReceipt,
) -> Result<()> {
    if commit_is_visible(store, router, receipt).await? {
        return Ok(());
    }
    Err(corrupt(
        router.capsule_plan_receipt_path(receipt.plan_id()).as_ref(),
        "capsule mirror plan receipt names an unavailable commit marker",
    ))
}

async fn commit_is_visible(
    store: &Store,
    router: &StoreLayout<Store>,
    receipt: &CapsulePlanReceipt,
) -> Result<bool> {
    match read_committed_record(store, router, receipt).await? {
        None => Ok(false),
        Some(CommitEvidence::Marker) => Ok(true),
        Some(CommitEvidence::Coordinator(body)) => {
            ensure_commit_marker(store, router, receipt.committed_activation_id(), body).await?;
            Ok(true)
        }
    }
}

enum CommitEvidence {
    Marker,
    Coordinator(Bytes),
}

async fn read_committed_record(
    store: &Store,
    router: &StoreLayout<Store>,
    receipt: &CapsulePlanReceipt,
) -> Result<Option<CommitEvidence>> {
    // Immutable commitment survives coordinator retirement. A still-present
    // committed coordinator also proves success when its marker reply was lost.
    for (path, immutable) in [
        (
            router.capsule_committed_transaction_path(receipt.committed_activation_id()),
            true,
        ),
        (
            router.capsule_transaction_path(receipt.committed_activation_id()),
            false,
        ),
    ] {
        let (body, _) = match store
            .get_with_etag_bounded(&path, super::MAX_CAPSULE_TRANSACTION_RECORD_BYTES)
            .await
        {
            Ok(value) => value,
            Err(StorageError::NotFound { .. }) => continue,
            Err(error) => return Err(error.into()),
        };
        let record = CapsuleTransactionRecord::decode(&body)?;
        if record.activation_id() != receipt.committed_activation_id()
            || !record.contains_transaction(&receipt.transaction.id()?)
        {
            return Err(corrupt(
                path.as_ref(),
                "transaction record does not match its plan intent",
            ));
        }
        if record.status() == CapsuleTransactionStatus::Committed {
            return Ok(Some(if immutable {
                CommitEvidence::Marker
            } else {
                CommitEvidence::Coordinator(body)
            }));
        }
        if immutable {
            return Err(corrupt(
                path.as_ref(),
                "immutable commit marker is not committed",
            ));
        }
        return Ok(None);
    }
    Ok(None)
}

async fn ensure_commit_marker(
    store: &Store,
    router: &StoreLayout<Store>,
    activation: &str,
    body: Bytes,
) -> Result<()> {
    let path = router.capsule_committed_transaction_path(activation);
    if store.put_if_absent_verified(&path, body.clone()).await? {
        return Ok(());
    }
    let (actual, _) = store
        .get_with_etag_bounded(&path, super::MAX_CAPSULE_TRANSACTION_RECORD_BYTES)
        .await?;
    if actual == body {
        Ok(())
    } else {
        Err(corrupt(
            path.as_ref(),
            "committed marker conflicts with its transaction record",
        ))
    }
}

fn validate(repo_prefix: &str, receipt: &CapsulePlanReceipt) -> Result<()> {
    if receipt.version != CAPSULE_PLAN_VERSION || receipt.repo_prefix != repo_prefix {
        return Err(corrupt(
            "capsule mirror plan receipt",
            "receipt version or repository identity is invalid",
        ));
    }
    validate_content_hash(
        &receipt.plan_id,
        "mirror plan id",
        "capsule mirror plan receipt",
    )?;
    validate_content_hash(
        &receipt.activation_id,
        "activation id",
        "capsule mirror plan receipt",
    )?;
    if let Some(committed_activation_id) = &receipt.committed_activation_id {
        validate_content_hash(
            committed_activation_id,
            "committed activation id",
            "capsule mirror plan receipt",
        )?;
        if committed_activation_id == &receipt.activation_id {
            return Err(corrupt(
                "capsule mirror plan receipt",
                "receipt redundantly names its intended activation as repaired",
            ));
        }
    }
    if receipt.transaction.plan_id() != Some(receipt.plan_id.as_str()) {
        return Err(corrupt(
            "capsule mirror plan receipt",
            "transaction does not commit the receipt plan identity",
        ));
    }
    receipt.transaction.id().map(|_| ())
}

async fn read_optional(
    store: &Store,
    path: &object_store::path::Path,
) -> Result<Option<CapsulePlanReceipt>> {
    let (body, _) = match store
        .get_with_etag_bounded(path, MAX_CAPSULE_PLAN_BYTES)
        .await
    {
        Ok(value) => value,
        Err(StorageError::NotFound { .. }) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let receipt: CapsulePlanReceipt = serde_json::from_slice(&body)
        .map_err(|error| corrupt(path.as_ref(), format!("invalid plan receipt JSON: {error}")))?;
    let canonical = serde_json::to_vec(&receipt)
        .map_err(|error| MetadataError::Internal(format!("serialize capsule plan: {error}")))?;
    if canonical != body {
        return Err(corrupt(
            path.as_ref(),
            "plan object is not canonically encoded",
        ));
    }
    Ok(Some(receipt))
}

fn encode(receipt: &CapsulePlanReceipt) -> Result<Bytes> {
    let body = serde_json::to_vec(receipt)
        .map(Bytes::from)
        .map_err(|error| MetadataError::Internal(format!("serialize capsule plan: {error}")))?;
    if body.len() as u64 > MAX_CAPSULE_PLAN_BYTES {
        return Err(MetadataError::CapsulePlanSize {
            bytes: body.len() as u64,
            maximum: MAX_CAPSULE_PLAN_BYTES,
        });
    }
    Ok(body)
}

async fn write_exact(
    store: &Store,
    path: &object_store::path::Path,
    receipt: &CapsulePlanReceipt,
) -> Result<()> {
    let body = encode(receipt)?;
    match store.create_strict(path, body.clone()).await {
        Ok(()) => Ok(()),
        Err(StorageError::StateConflict { .. }) => {
            let (actual, _) = store
                .get_with_etag_bounded(path, MAX_CAPSULE_PLAN_BYTES)
                .await?;
            if actual == body {
                Ok(())
            } else {
                Err(corrupt(
                    path.as_ref(),
                    "plan object conflicts with its immutable identity",
                ))
            }
        }
        Err(error) => Err(error.into()),
    }
}

fn corrupt(path: &str, reason: impl Into<String>) -> MetadataError {
    MetadataError::CorruptObject {
        path: path.to_owned(),
        reason: reason.into(),
    }
}

#[cfg(test)]
#[path = "plan_tests.rs"]
mod tests;
