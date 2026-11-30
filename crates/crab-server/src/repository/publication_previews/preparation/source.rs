use super::*;
use crab_metadata::capsule_protocol::{
    self, CapsuleTransactionRecord, CapsuleTransactionStatus, MAX_CAPSULE_TRANSACTION_RECORD_BYTES,
};
use futures_util::StreamExt;
use object_store::path::Path;
use std::collections::BTreeSet;

// Match the capsule plan codec ceiling; do not allocate an unbounded original.
const MAX_PLAN_BYTES: u64 = 64 * 1024;

async fn optional(store: &Store, path: &Path, limit: u64) -> Result<Option<Bytes>> {
    match store.get_with_etag_bounded(path, limit).await {
        Ok((bytes, _)) => Ok(Some(bytes)),
        Err(StorageError::NotFound { .. }) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

async fn entry(store: &Store, layout: &StoreLayout<Store>, plan: String) -> Result<Entry> {
    let intent_bytes = optional(
        store,
        &layout.capsule_plan_intent_path(&plan),
        MAX_PLAN_BYTES,
    )
    .await?;
    let terminal_bytes = optional(
        store,
        &layout.capsule_plan_receipt_path(&plan),
        MAX_PLAN_BYTES,
    )
    .await?;
    let intent = if intent_bytes.is_some() {
        capsule_protocol::read_capsule_plan_intent(store, layout, &plan).await?
    } else {
        None
    };
    let committed = capsule_protocol::read_capsule_plan_receipt(store, layout, &plan).await?;
    if let Some(value) = &intent {
        let expected = intent_bytes.as_ref().ok_or(Error::Changed)?;
        if serde_json::from_slice::<capsule_protocol::CapsulePlanReceipt>(expected)? != *value {
            return Err(Error::Changed);
        }
    } else if intent_bytes.is_some() {
        return Err(Error::Changed);
    }
    if let Some(value) = &committed {
        let expected = terminal_bytes
            .as_ref()
            .or(intent_bytes.as_ref())
            .ok_or(Error::Changed)?;
        if serde_json::from_slice::<capsule_protocol::CapsulePlanReceipt>(expected)? != *value {
            return Err(Error::Changed);
        }
    }

    if let (Some(intent), Some(terminal)) = (&intent, &committed) {
        if intent.activation_id() != terminal.activation_id()
            || intent.transaction() != terminal.transaction()
        {
            return Err(Error::Invalid(
                "Publication terminal receipt belongs to another exact intent",
            ));
        }
    }
    let activation = committed
        .as_ref()
        .map(|value| value.committed_activation_id().to_owned())
        .or_else(|| {
            intent
                .as_ref()
                .map(|value| value.activation_id().to_owned())
        });
    let mut coordinator = None;
    let outcome = if committed.is_some() {
        Outcome::Committed
    } else if terminal_bytes.is_some() {
        Outcome::Unresolved
    } else if let Some(intent) = &intent {
        let path = layout.capsule_transaction_path(intent.activation_id());
        coordinator = optional(store, &path, MAX_CAPSULE_TRANSACTION_RECORD_BYTES).await?;
        match coordinator.as_ref() {
            Some(bytes) => {
                let record = CapsuleTransactionRecord::decode(bytes)?;
                if record.activation_id() != intent.activation_id()
                    || record.transaction_id() != intent.transaction().id()?
                {
                    return Err(Error::Invalid(
                        "Publication coordinator belongs to another exact intent",
                    ));
                }
                match record.status() {
                    CapsuleTransactionStatus::Aborted => Outcome::Aborted,
                    _ => Outcome::Unresolved,
                }
            }
            None => Outcome::Unresolved,
        }
    } else {
        // Recovery artifacts alone never crossed prepare_capsule_plan. Drained
        // original writers and the new signed protocol prevent later adoption.
        Outcome::Unattempted
    };
    let digest =
        |bytes: &Option<Bytes>| bytes.as_ref().map(|value| *blake3::hash(value).as_bytes());
    let source_digest = blake3::derive_key(
        "crab retained publication reservation v2",
        &serde_json::to_vec(&(
            &plan,
            digest(&intent_bytes),
            digest(&terminal_bytes),
            digest(&coordinator),
            &outcome,
        ))?,
    );
    Ok(Entry {
        plan,
        source_digest,
        activation,
        outcome,
    })
}

pub(super) async fn page(
    store: &Store,
    layout: &StoreLayout<Store>,
    after: Option<&str>,
    cancel: &CancellationToken,
) -> Result<(Vec<Entry>, Option<String>)> {
    let prefix = layout.repo_path("v2/plans");
    let scope = format!("{prefix}/");
    let mut selected = BTreeSet::new();
    let mut listing = store.inner().list(Some(&prefix));
    loop {
        let item = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(Error::Invalid("Publication inventory was cancelled")),
            item = listing.next() => item,
        };
        let Some(item) = item else {
            break;
        };
        let item =
            item.map_err(|error| crab_storage::map_object_store_error(error, prefix.as_ref()))?;
        let tail = item
            .location
            .as_ref()
            .strip_prefix(&scope)
            .ok_or(Error::Invalid(
                "Publication inventory escaped its exact prefix",
            ))?;
        let (plan, kind) = tail
            .split_once('/')
            .ok_or(Error::Invalid("Publication inventory key is malformed"))?;
        let recovery = kind == "recovery/pack"
            || ["recovery/xorbs/", "recovery/shards/", "recovery/lfs/"]
                .iter()
                .any(|prefix| kind.strip_prefix(prefix).is_some_and(valid_plan));
        if !valid_plan(plan) || !(matches!(kind, "intent.json" | "terminal.json") || recovery) {
            return Err(Error::Invalid("Publication inventory key is unsupported"));
        }
        if after.is_some_and(|after| plan <= after) {
            continue;
        }
        selected.insert(plan.to_owned());
        if selected.len() > BATCH + 1 {
            selected.pop_last();
        }
    }
    let more = selected.len() > BATCH;
    if more {
        selected.pop_last();
    }
    let next = more.then(|| selected.last().cloned()).flatten();
    let mut entries = Vec::with_capacity(selected.len());
    for plan in selected {
        if cancel.is_cancelled() {
            return Err(Error::Invalid("Publication inventory was cancelled"));
        }
        let entry = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(Error::Invalid("Publication inventory was cancelled")),
            entry = entry(store, layout, plan) => entry?,
        };
        entries.push(entry);
    }
    Ok((entries, next))
}
