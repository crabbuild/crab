//! One object-store visibility CAS for independent, coordinator-authorized branch moves.
use crab_coordination::write_coordinator::CoordinatedCapsulePublication;
use crab_metadata::capsule_protocol::{
    CapsulePlanReceipt, CapsuleTransactionRecord, MAX_CAPSULE_GROUP_SIZE, prepare_capsule_plan,
    publish_capsule_plan_repair_receipt,
};
use futures_util::future::join_all;

use super::{
    CapsuleTransaction, PreparedCapsulePublication, Repair, Result, RootSnapshot, Store,
    StoreLayout, WriteError, activation_id, commit_record, load_coordinated_publication, open_root,
    prepare_repair, verify_ref_epoch,
};

fn invalid(reason: &str) -> WriteError {
    WriteError::CorruptObject {
        path: "capsule publication group".to_owned(),
        reason: reason.to_owned(),
    }
}

/// Identify the activation for an ordered group of coordinated publications.
pub fn group_activation_id(descriptors: &[CoordinatedCapsulePublication]) -> Result<String> {
    if !(2..=MAX_CAPSULE_GROUP_SIZE).contains(&descriptors.len()) {
        return Err(invalid("invalid group size"));
    }
    // Recovery receives the exact ordered Cell decision. Bind the immutable
    // plan intents to the same attempted activation even after an owner change.
    let mut hash = blake3::Hasher::new_derive_key("crab coordinated capsule group activation v2");
    for descriptor in descriptors {
        hash.update(descriptor.activation_id.as_bytes());
    }
    Ok(hash.finalize().to_hex().to_string())
}

pub(super) async fn intents(
    router: &StoreLayout<Store>,
    transactions: &[CapsuleTransaction],
    activation: &str,
) -> Result<Vec<CapsulePlanReceipt>> {
    let writes = transactions
        .iter()
        .map(|transaction| prepare_capsule_plan(router.store(), router, transaction, activation));
    // Drain all in-flight writes before allowing the caller to release any plan lease.
    Ok(join_all(writes)
        .await
        .into_iter()
        .collect::<crab_metadata::error::Result<_>>()?)
}

/// Publish a durable coordinator decision under all original ref, plan and GC leases.
///
/// Callers must await resolution even after cancellation. Each plan intent and
/// the shared immutable marker together prove the corresponding commit.
/// A singleton retains its original descriptor and version-one record.
pub async fn publish_authorized_group(
    router: &StoreLayout<Store>,
    recent: &crab_metadata::capsule_protocol::CommittedActivations,
    publications: Vec<PreparedCapsulePublication>,
) -> Result<RootSnapshot> {
    let descriptors = publications
        .iter()
        .map(PreparedCapsulePublication::coordinated_publication)
        .collect::<Result<Vec<_>>>()?;
    let activation = match descriptors.as_slice() {
        [only] => only.activation_id.clone(),
        _ => group_activation_id(&descriptors)?,
    };
    let base = publications
        .first()
        .ok_or_else(|| invalid("empty group"))?
        .base
        .clone();
    let root = base.record().root();
    let mut transactions = Vec::new();
    let mut refs = Vec::new();
    for publication in publications {
        publication.group_branch()?;
        let other = publication.base.record().root();
        if root.repository_id() != other.repository_id()
            || root.ref_epoch() != other.ref_epoch()
            || publication.refs.len() != 1
        {
            return Err(invalid("group crosses a repository or ref epoch"));
        }
        transactions.push(publication.transaction);
        refs.extend(publication.refs);
    }
    // Singleton repair looks up the descriptor's activation directly. Its
    // immutable intent and marker prove success without another receipt PUT.
    let preparing = match transactions.as_slice() {
        [only] => CapsuleTransactionRecord::preparing(activation, only.id()?)?,
        _ => CapsuleTransactionRecord::preparing_group(activation, &transactions)?,
    };
    let (committed, _) =
        commit_record(router, preparing, refs, &transactions, None, None, None).await?;
    let observed = verify_ref_epoch(router, &base).await?;
    recent.record_published(router, root, committed);
    Ok(observed)
}

/// Repair an entire outstanding group under the renewed plan, ref and GC leases.
///
/// A prior attempt may have installed only some invisible heads. Resolving
/// those heads aborts the old preparation before a fresh group CAS is tried.
pub async fn repair_authorized_group(
    router: &StoreLayout<Store>,
    descriptors: &[CoordinatedCapsulePublication],
) -> Result<RootSnapshot> {
    let original = group_activation_id(descriptors)?;
    let base = open_root(router).await?;
    base.record().root().require_current_format()?;
    let mut transactions = Vec::new();
    let mut refs = Vec::new();
    let mut visible = None;
    for descriptor in descriptors {
        let (run, _, transaction) = load_coordinated_publication(router, descriptor).await?;
        match prepare_repair(router, &base, descriptor, &run, &transaction).await? {
            Repair::Visible(id) => {
                if visible.as_ref().is_some_and(|prior| prior != &id) {
                    return Err(invalid("group has conflicting activations"));
                }
                visible = Some(id);
            }
            Repair::Pending(heads) => refs.extend(heads),
        }
        transactions.push(transaction);
    }
    let activation = match visible {
        Some(id) if refs.is_empty() => id,
        Some(_) => return Err(invalid("partial visibility of a committed group")),
        None => activation_id(&original),
    };
    let record = CapsuleTransactionRecord::preparing_group(activation.clone(), &transactions)?;
    let plans = intents(router, &transactions, &original).await?;
    if refs.is_empty() {
        let path = router.capsule_committed_transaction_path(&activation);
        let (bytes, _) = router
            .store()
            .get_with_etag_bounded(
                &path,
                crab_metadata::capsule_protocol::MAX_CAPSULE_TRANSACTION_RECORD_BYTES,
            )
            .await?;
        if CapsuleTransactionRecord::decode(&bytes)? != record.commit()? {
            return Err(invalid("committed marker differs from the group decision"));
        }
    } else {
        commit_record(router, record, refs, &[], None, None, None).await?;
    }
    if activation != original {
        // The immutable intents still name the first attempt. Record the
        // replacement activation before dropping the Cell's recovery pins.
        for plan in plans {
            publish_capsule_plan_repair_receipt(router.store(), router, &plan, &activation).await?;
        }
    }
    verify_ref_epoch(router, &base).await
}
