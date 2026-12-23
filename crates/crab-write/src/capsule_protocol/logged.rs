//! Publication through a caller's durable log, installed at the origin afterwards.
use std::collections::{BTreeMap, BTreeSet};

use crab_coordination::write_coordinator::CoordinatedCapsulePublication;
use crab_metadata::capsule_protocol::{AcceptedRefHead, capsule_ref_name_key};

use super::{
    Bytes, Capsule, CapsuleRefHead, CapsuleTransaction, RefHeadSnapshot, RepositoryRoot, Result,
    RootSnapshot, Store, StoreLayout, WriteError, coordinated_publication_descriptor,
    fetch_ref_head, leaf_with_history, predecessor_pages, resolve_ref_head, run_pointer,
    successors, validate_capsule_binding, write_ref_head,
};

/// One verified publication that a durable log can commit before any origin write.
#[derive(Debug, Clone)]
pub struct LoggedPublication {
    pub publication: CoordinatedCapsulePublication,
    /// Exact ref states this publication installs, in transaction order.
    pub heads: Vec<AcceptedRefHead>,
    /// Immutable run named by `publication`. It must reach the origin before a head does.
    pub leaf: Bytes,
}

/// Build a publication on the ref heads that the log owner currently shows.
///
/// `current` holds the committed head of each edited ref that has one. This writes
/// nothing. The log must reject the entry if another entry moved a ref since.
pub async fn prepare_logged(
    router: &StoreLayout<Store>,
    base: &RootSnapshot,
    transaction: &CapsuleTransaction,
    capsule: Capsule,
    current: &BTreeMap<String, CapsuleRefHead>,
) -> Result<LoggedPublication> {
    validate_capsule_binding(base, transaction, &capsule)?;
    let root = base.record().root();
    let mut snapshots = Vec::with_capacity(transaction.edits().len());
    for edit in transaction.edits() {
        let name = edit.ref_name();
        let head = match current.get(name) {
            Some(head) => head.clone(),
            None => CapsuleRefHead::from_root(
                name,
                root.ref_epoch().to_owned(),
                root.refs().get(name).cloned(),
                root.peeled_refs().get(name).cloned(),
            )?,
        };
        if head.ref_epoch() != root.ref_epoch() || head.prepared_activation_id().is_some() {
            return Err(WriteError::Internal(
                "a logged publication requires committed heads of the current epoch".to_owned(),
            ));
        }
        let visible = head.visible(&BTreeSet::new()).clone();
        // A checkpoint can move the base past these inline pages. Keep the
        // walk off this future's stack, as conditional publication does.
        let visible = Box::pin(visible.linked_base(router, root, name)).await?;
        snapshots.push(RefHeadSnapshot {
            head,
            visible,
            etag: None,
        });
    }
    let history = predecessor_pages(router, transaction, &snapshots)?;
    let predecessors = snapshots
        .iter()
        .map(|snapshot| {
            let shown = snapshot.head.visible(&BTreeSet::new());
            shown.transaction_id().map(str::to_owned)
        })
        .collect::<Vec<_>>();
    let run =
        tokio::task::spawn_blocking(move || leaf_with_history(capsule, history, None)).await??;
    let id = transaction.id()?;
    let refs = successors(
        transaction,
        snapshots,
        &id,
        &run_pointer(&run)?,
        run.ref_history(),
    )?;
    let heads = predecessors
        .into_iter()
        .zip(refs)
        .map(|(predecessor, prepared)| {
            // Reject an oversized head while the push can still fail cleanly.
            prepared.candidate.encode()?;
            Ok(AcceptedRefHead {
                predecessor,
                head: prepared.candidate,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(LoggedPublication {
        publication: coordinated_publication_descriptor(
            base.record().digest(),
            &id,
            run.hash(),
            run.bytes().len() as u64,
        ),
        heads,
        leaf: run.bytes().clone(),
    })
}

/// Exact head bytes and version left at the origin by one installation.
pub struct InstalledHead(RefHeadSnapshot);

/// Install the newest logged head of one ref with a single conditional write.
///
/// `chain` holds the ref's uninstalled entries in log order. Every leaf it names
/// must already be stored. The caller owns the log and holds the publication pin
/// under which it captured `root`, so the ref epoch cannot rotate here.
///
/// Pass the previous result as `known` to skip reading the head again. Repeating
/// a call after an uncertain outcome is safe. `RefChanged` means that the origin
/// shows a transaction outside the chain: another publisher moved the ref.
pub async fn install_logged_head(
    router: &StoreLayout<Store>,
    root: &RepositoryRoot,
    chain: &[AcceptedRefHead],
    known: Option<InstalledHead>,
) -> Result<InstalledHead> {
    let last = chain
        .last()
        .ok_or_else(|| WriteError::Internal("no logged head to install".to_owned()))?;
    if let Some(InstalledHead(origin)) = known {
        match install(router, chain, last, origin).await {
            Err(WriteError::RefChanged { .. }) => {}
            result => return result,
        }
    }
    let name = last.head.ref_name();
    let captured = fetch_ref_head(router, name).await?;
    let origin = resolve_ref_head(router, root, name, captured, None).await?;
    install(router, chain, last, origin).await
}

async fn install(
    router: &StoreLayout<Store>,
    chain: &[AcceptedRefHead],
    last: &AcceptedRefHead,
    origin: RefHeadSnapshot,
) -> Result<InstalledHead> {
    let shown = origin.visible.transaction_id();
    let shows = |entry: &AcceptedRefHead| {
        let state = entry.head.visible(&BTreeSet::new());
        state.transaction_id() == shown
    };
    if shows(last) {
        return Ok(InstalledHead(origin));
    }
    let joins = |entry: &AcceptedRefHead| entry.predecessor.as_deref() == shown;
    if !chain.iter().any(joins) {
        let name = last.head.ref_name();
        return Err(WriteError::RefChanged {
            ref_name: name.to_owned(),
            path: router
                .capsule_ref_head_path(&capsule_ref_name_key(name))
                .to_string(),
        });
    }
    let etag = write_ref_head(router, &origin, &last.head).await?;
    Ok(InstalledHead(RefHeadSnapshot {
        head: last.head.clone(),
        visible: last.head.visible(&BTreeSet::new()).clone(),
        etag: Some(etag),
    }))
}

#[cfg(test)]
#[path = "logged_tests.rs"]
mod tests;
