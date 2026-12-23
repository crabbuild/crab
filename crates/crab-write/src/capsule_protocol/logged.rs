//! Publication through a caller's durable log, installed at the origin afterwards.
use std::collections::{BTreeMap, BTreeSet};

use crab_coordination::write_coordinator::CoordinatedCapsulePublication;
use crab_metadata::capsule_protocol::{
    AcceptedRefHead, CapsuleTransactionRecord, capsule_ref_name_key,
};
use futures_util::{StreamExt, stream};

use super::{
    Bytes, Capsule, CapsuleRefHead, CapsuleTransaction, PreparedRefHead, RefHeadSnapshot,
    RepositoryRoot, Result, RootSnapshot, Store, StoreLayout, WriteError, activation_id,
    commit_record, coordinated_publication_descriptor, fetch_ref_head, leaf_with_history,
    predecessor_pages, resolve_ref_head, run_pointer, successors, validate_capsule_binding,
    write_ref_head,
};

/// Independent refs that one installation writes at a time.
const INSTALL_CONCURRENCY: usize = 8;
/// Heads that a log owner remembers. Forgetting one costs a read.
const KNOWN_HEADS: usize = 1024;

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

/// Exact ref heads that one log owner left at the origin, to extend without a read.
#[derive(Default)]
pub struct InstalledHeads(BTreeMap<String, RefHeadSnapshot>);

/// Show the refs of successive logged publications at the origin.
///
/// `entries` holds the heads of each publication in log order. Successive heads of
/// one ref take a single conditional write. The refs of one publication become
/// visible together, because readers reject a capture that shows only some of them.
/// Every leaf that the heads name must already be stored. The caller owns the log and
/// holds the publication pin under which it captured `root`, so the ref epoch cannot
/// rotate here.
///
/// The origin may already show any of these heads, so repeating a call after an
/// uncertain outcome is safe. `RefChanged` means that it shows a transaction that is
/// neither among them nor right before them: another publisher moved the ref.
pub async fn install_logged(
    router: &StoreLayout<Store>,
    root: &RepositoryRoot,
    entries: &[&[AcceptedRefHead]],
    installed: &mut InstalledHeads,
) -> Result<()> {
    if installed.0.len() > KNOWN_HEADS {
        installed.0.clear();
    }
    let work = parts(entries).into_iter().map(|part| {
        let names = part.chains.keys();
        let known = names.filter_map(|name| installed.0.remove_entry(*name));
        // One push of several refs carries the state machine of its group commit.
        Box::pin(install_part(router, root, known.collect(), part))
    });
    // Finish every part that started. Dropping a conditional write loses its outcome.
    let results = stream::iter(work.collect::<Vec<_>>())
        .buffer_unordered(INSTALL_CONCURRENCY)
        .collect::<Vec<_>>()
        .await;
    let mut failure = None;
    for result in results {
        match result {
            Ok(heads) => installed.0.extend(heads),
            Err(error) => failure = failure.or(Some(error)),
        }
    }
    failure.map_or(Ok(()), Err)
}

/// Publications that share a ref, directly or through others.
#[derive(Default)]
struct Part<'a> {
    /// Successive heads of each ref.
    chains: BTreeMap<&'a str, Vec<&'a AcceptedRefHead>>,
    /// Heads that become visible together, each with its place in its chain. The
    /// steps leave out heads that a later step replaces.
    steps: Vec<Vec<(usize, &'a AcceptedRefHead)>>,
}

fn parts<'a>(entries: &[&'a [AcceptedRefHead]]) -> Vec<Part<'a>> {
    let mut parts = Vec::<Part<'a>>::new();
    for heads in entries.iter().copied() {
        let names = heads.iter().map(|entry| entry.head.ref_name());
        let names = names.collect::<BTreeSet<_>>();
        let (shared, mut others): (Vec<_>, Vec<_>) = parts
            .into_iter()
            .partition(|part| names.iter().any(|name| part.chains.contains_key(name)));
        let mut part = Part::default();
        for shared in shared {
            part.chains.extend(shared.chains);
            part.steps.extend(shared.steps);
        }
        // This step replaces earlier ones that moved only its refs. One that also
        // moved another ref has to become visible first.
        for index in (0..part.steps.len()).rev() {
            let mut refs = part.steps[index]
                .iter()
                .map(|(_, entry)| names.contains(entry.head.ref_name()));
            if refs.clone().all(|moved| moved) {
                part.steps.remove(index);
            } else if refs.any(|moved| moved) {
                break;
            }
        }
        let step = heads.iter().map(|entry| {
            let chain = part.chains.entry(entry.head.ref_name()).or_default();
            chain.push(entry);
            (chain.len(), entry)
        });
        let step = step.collect();
        part.steps.push(step);
        others.push(part);
        parts = others;
    }
    parts
}

async fn install_part(
    router: &StoreLayout<Store>,
    root: &RepositoryRoot,
    mut known: BTreeMap<String, RefHeadSnapshot>,
    part: Part<'_>,
) -> Result<BTreeMap<String, RefHeadSnapshot>> {
    let mut origins = BTreeMap::new();
    let mut shown = BTreeMap::new();
    for (name, chain) in part.chains {
        let (origin, place) = locate(router, root, name, &chain, known.remove(name)).await?;
        origins.insert(name.to_owned(), origin);
        shown.insert(name, place);
    }
    for step in part.steps {
        let mut heads = Vec::with_capacity(step.len());
        for (place, entry) in step {
            let name = entry.head.ref_name();
            // An earlier attempt can have installed this head or a later one.
            if shown.get(name).is_some_and(|shown| place > *shown)
                && let Some(original) = origins.remove(name)
            {
                let candidate = entry.head.clone();
                heads.push(PreparedRefHead {
                    original,
                    candidate,
                });
            }
        }
        origins.extend(show(router, heads).await?);
    }
    Ok(origins)
}

/// Find the origin's head of one ref, and how many heads of `chain` it includes.
async fn locate(
    router: &StoreLayout<Store>,
    root: &RepositoryRoot,
    name: &str,
    chain: &[&AcceptedRefHead],
    known: Option<RefHeadSnapshot>,
) -> Result<(RefHeadSnapshot, usize)> {
    let place = |origin: &RefHeadSnapshot| {
        let shown = origin.visible.transaction_id();
        let last = chain.iter().rposition(|entry| {
            let state = entry.head.visible(&BTreeSet::new());
            state.transaction_id() == shown
        });
        match last {
            Some(last) => Some(last + 1),
            None => (chain.first()?.predecessor.as_deref() == shown).then_some(0),
        }
    };
    if let Some(origin) = known
        && let Some(place) = place(&origin)
    {
        return Ok((origin, place));
    }
    let captured = fetch_ref_head(router, name).await?;
    let origin = resolve_ref_head(router, root, name, captured, None).await?;
    let Some(place) = place(&origin) else {
        return Err(WriteError::RefChanged {
            ref_name: name.to_owned(),
            path: router
                .capsule_ref_head_path(&capsule_ref_name_key(name))
                .to_string(),
        });
    };
    Ok((origin, place))
}

/// Make the heads of one publication visible at once.
async fn show(
    router: &StoreLayout<Store>,
    mut heads: Vec<PreparedRefHead>,
) -> Result<Vec<(String, RefHeadSnapshot)>> {
    let mut active = BTreeSet::new();
    let written = if heads.len() < 2 {
        let Some(PreparedRefHead {
            original,
            candidate,
        }) = heads.pop()
        else {
            return Ok(Vec::new());
        };
        let etag = write_ref_head(router, &original, &candidate).await?;
        vec![(original, candidate, etag)]
    } else {
        let state = heads[0].candidate.visible(&active);
        let transaction = state.transaction_id().ok_or_else(|| {
            WriteError::Internal("logged publication has no transaction identity".to_owned())
        })?;
        let activation = activation_id(transaction);
        let record =
            CapsuleTransactionRecord::preparing(activation.clone(), transaction.to_owned())?;
        active.insert(activation);
        let (_, written) = commit_record(router, record, heads, &[], None, None).await?;
        written
    };
    let shown = written.into_iter().map(|(_, head, etag)| {
        let snapshot = RefHeadSnapshot {
            visible: head.visible(&active).clone(),
            etag: Some(etag),
            head,
        };
        (snapshot.head.ref_name().to_owned(), snapshot)
    });
    Ok(shown.collect())
}

#[cfg(test)]
#[path = "logged_tests.rs"]
mod tests;
