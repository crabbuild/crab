//! Publication through a caller's durable log, installed at the origin afterwards.
use std::collections::{BTreeMap, BTreeSet};

use crab_metadata::capsule_protocol::{
    AcceptedPublication, AcceptedRef, CapsuleRefState, CapsuleTransactionRecord,
    capsule_ref_name_key,
};
use futures_util::{StreamExt, TryStreamExt, stream};

use super::{
    Bytes, Capsule, CapsulePointer, CapsuleRefHead, CapsuleRun, CapsuleTransaction, INLINE_BYTES,
    PreparedRefHead, RefHeadSnapshot, RefHistory, RepositoryRoot, Result, RootSnapshot, Store,
    StoreLayout, WriteError, activation_id, capsule_leaf_run, commit_record, fetch_ref_head,
    holds_files, resolve_ref_head, run_pointer, validate_capsule_binding, write_ref_head,
};

mod order;
use order::{Entry, Step, groups, parts, rounds};

mod writes;
pub use writes::OriginWrites;

/// Independent parts that one installation works on at a time.
///
/// The pushes of many developers mostly move a branch each, and share nothing. Every such
/// branch waits for a run and then for its head. Accepted pushes that wait longer than new
/// ones arrive fill the log's room, and then every push waits for the origin.
/// [`OriginWrites`] decides how many of the parts write.
const PART_CONCURRENCY: usize = writes::MOST;
/// Refs of one part that it writes at a time.
const REF_CONCURRENCY: usize = 8;
/// Runs of one part that it uploads at a time.
const UPLOAD_CONCURRENCY: usize = 4;
/// Heads that a log owner remembers. Forgetting one costs a read.
const KNOWN_HEADS: usize = 1024;

/// One verified publication that a durable log can commit before any origin write.
#[derive(Debug, Clone)]
pub struct LoggedPublication {
    pub accepted: AcceptedPublication,
    /// The run that `accepted` names.
    pub leaf: CapsuleRun,
}

/// Build a publication on the ref heads that the log owner currently shows.
///
/// `current` holds the committed head of each edited ref that has one, and `lenders`
/// the ref whose tip the evidence of an edited ref builds on. This makes no request.
/// The log must reject the entry if another entry moved any of these refs since.
///
/// The capsule holds Git objects only. A content claim names the object that has a file,
/// which a shared run would replace, and a later push that uses the file again does not
/// say whose leaf describes it.
pub async fn prepare_logged(
    router: &StoreLayout<Store>,
    base: &RootSnapshot,
    transaction: &CapsuleTransaction,
    capsule: Capsule,
    current: &BTreeMap<String, CapsuleRefHead>,
    lenders: &BTreeMap<String, String>,
) -> Result<LoggedPublication> {
    validate_capsule_binding(base, transaction, &capsule)?;
    if holds_files(&capsule) {
        return Err(WriteError::Internal(
            "a logged publication cannot hold files".to_owned(),
        ));
    }
    let root = base.record().root();
    let inactive = BTreeSet::new();
    let mut refs = Vec::with_capacity(transaction.edits().len());
    for edit in transaction.edits() {
        let name = edit.ref_name();
        let head = current.get(name);
        if head.is_some_and(|head| {
            head.ref_epoch() != root.ref_epoch() || head.prepared_activation_id().is_some()
        }) {
            return Err(WriteError::Internal(
                "a logged publication requires committed heads of the current epoch".to_owned(),
            ));
        }
        let shown = head.map(|head| head.visible(&inactive));
        let oid = match shown {
            Some(state) => state.oid(),
            None => root.refs().get(name).map(String::as_str),
        };
        if oid != edit.expected_old() {
            return Err(ref_changed(router, name));
        }
        let predecessor = shown.and_then(CapsuleRefState::transaction_id);
        refs.push(AcceptedRef {
            name: name.to_owned(),
            predecessor: predecessor.map(str::to_owned),
            oid: edit.new_oid().map(str::to_owned),
            peeled_oid: edit.peeled_oid().map(str::to_owned),
            lender: lenders.get(name).cloned(),
        });
    }
    let run = if (capsule.bytes().len() as u64) < INLINE_BYTES {
        capsule_leaf_run(capsule)?
    } else {
        tokio::task::spawn_blocking(move || capsule_leaf_run(capsule)).await??
    };
    let accepted = AcceptedPublication {
        ref_epoch: root.ref_epoch().to_owned(),
        leaf: run_pointer(&run)?,
        refs,
    };
    // A head that nobody could show has to fail the push before the log commits it.
    for moved in &accepted.refs {
        let shown = current.get(&moved.name);
        let shown = shown.map(|head| head.visible(&inactive));
        CapsuleRefHead::accepted(root, shown, &accepted, moved)?;
    }
    Ok(LoggedPublication {
        accepted,
        leaf: run,
    })
}

fn ref_changed(router: &StoreLayout<Store>, name: &str) -> WriteError {
    let path = router.capsule_ref_head_path(&capsule_ref_name_key(name));
    WriteError::RefChanged {
        ref_name: name.to_owned(),
        path: path.to_string(),
    }
}

/// Exact ref heads that one log owner left at the origin, to extend without a read.
#[derive(Default)]
pub struct InstalledHeads(BTreeMap<String, RefHeadSnapshot>);

impl InstalledHeads {
    /// Give a concurrent installer only the predecessors of the refs it owns.
    pub fn take_for(&mut self, publication: &AcceptedPublication) -> Self {
        let moved = publication.refs.iter();
        Self(moved.filter_map(|r| self.0.remove_entry(&r.name)).collect())
    }

    /// Return the exact conditional write results before another push takes these refs.
    pub fn remember(&mut self, heads: Self) {
        if self.0.len() + heads.0.len() > KNOWN_HEADS {
            self.0.clear();
        }
        self.0.extend(heads.0);
    }
}

/// One accepted publication to install.
#[derive(Clone, Copy)]
pub struct LogEntry<'a> {
    pub accepted: &'a AcceptedPublication,
    /// Nothing if the origin already holds the leaf.
    pub leaf: Option<&'a CapsuleRun>,
}

/// Show the refs of successive logged publications at the origin.
///
/// Supply `entries` in log order. Successive publications of the same refs share a run
/// and a conditional write per ref, so a busy ref costs the origin little more than a
/// quiet one. The caller owns the log and holds the publication pin under which it
/// captured `root`, so the ref epoch cannot rotate here.
///
/// The process can end after any write, so each origin state has to stand on its own:
/// the refs of one publication become visible together, because readers reject a capture
/// that shows only some of them. A ref never shows a commit whose objects or closure the
/// origin lacks, nor a name that conflicts with another one. A publication that needs an
/// earlier one of `entries` for that waits until the origin shows it.
///
/// The origin may already show any of these publications, so repeating a call after an
/// uncertain outcome is safe. It can leave runs that no head names. `RefChanged` means
/// that a ref shows a transaction that is neither among the entries nor right before
/// them: another publisher moved it.
///
/// All installations of a process share `writes`.
pub async fn install_logged(
    router: &StoreLayout<Store>,
    root: &RepositoryRoot,
    entries: &[LogEntry<'_>],
    installed: &mut InstalledHeads,
    writes: &OriginWrites,
) -> Result<()> {
    let epoch = root.ref_epoch();
    if entries
        .iter()
        .any(|entry| entry.accepted.ref_epoch != epoch)
    {
        return Err(WriteError::Internal(
            "a logged publication belongs to another ref epoch".to_owned(),
        ));
    }
    if installed.0.len() > KNOWN_HEADS {
        installed.0.clear();
    }
    let entries = Entry::read(entries).await?;
    let work = parts(entries).into_iter().map(|entries| {
        let refs = entries.iter().flat_map(|entry| &entry.accepted.refs);
        let known = refs.filter_map(|moved| installed.0.remove_entry(&moved.name));
        let known = known.collect();
        // One push of several refs carries the state machine of its group commit.
        Box::pin(install_part(router, root, known, entries, writes))
    });
    // Finish every part that started. Dropping a conditional write loses its outcome.
    let results = stream::iter(work.collect::<Vec<_>>())
        .buffer_unordered(PART_CONCURRENCY)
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

/// Transactions that successive entries give to one ref.
struct Chain<'a> {
    predecessor: Option<&'a str>,
    transactions: Vec<&'a str>,
}

async fn install_part(
    router: &StoreLayout<Store>,
    root: &RepositoryRoot,
    mut known: BTreeMap<String, RefHeadSnapshot>,
    entries: Vec<Entry<'_>>,
    writes: &OriginWrites,
) -> Result<BTreeMap<String, RefHeadSnapshot>> {
    let mut chains = BTreeMap::<_, Chain<'_>>::new();
    for entry in &entries {
        let transaction = entry.accepted.transaction_id()?;
        for moved in &entry.accepted.refs {
            let chain = chains.entry(moved.name.as_str()).or_insert_with(|| Chain {
                predecessor: moved.predecessor.as_deref(),
                transactions: Vec::new(),
            });
            chain.transactions.push(transaction);
        }
    }
    let mut origins = BTreeMap::new();
    let mut states = BTreeMap::new();
    let mut shown = BTreeMap::new();
    let located = chains.into_iter().map(|(name, chain)| {
        let known = known.remove(name);
        // The walk to an earlier page stays off this future's stack.
        Box::pin(async move {
            let (origin, count) = locate(router, root, name, &chain, known).await?;
            let mut state = None;
            if count < chain.transactions.len() {
                // A checkpoint can move the base past the inline pages of this head.
                let visible = origin.visible.clone();
                state = Some(visible.linked_base(router, root, name).await?);
            }
            Ok::<_, WriteError>((name, origin, count, state))
        })
    });
    let mut located = stream::iter(located.collect::<Vec<_>>()).buffer_unordered(REF_CONCURRENCY);
    while let Some((name, origin, count, state)) = located.try_next().await? {
        shown.insert(name, count);
        states.extend(state.map(|state| (name, state)));
        origins.insert(name.to_owned(), origin);
    }

    let mut objects = Vec::new();
    // Heads that become visible together, without those that a later step replaces.
    let mut steps = Vec::<Step<'_>>::new();
    for group in groups(entries, shown)? {
        let Some(last) = group.last() else { continue };
        let refs = &last.accepted.refs;
        let mut history = RefHistory::default();
        // The origin holds a leaf without bytes, so that one cannot carry pages.
        for moved in refs.iter().filter(|_| last.leaf.is_some()) {
            if let Some(state) = states.get(moved.name.as_str()) {
                history.include(&moved.name, state);
            }
        }
        let lenders = group.iter().flat_map(|entry| &entry.lenders);
        let mut step = Step {
            heads: BTreeMap::new(),
            lenders: lenders.copied().collect(),
        };
        let run = encode_run(group, &history, &mut objects).await?;
        for moved in refs {
            let name = moved.name.as_str();
            let state = states.remove(name).ok_or_else(|| lost(name))?;
            let (oid, peeled) = (moved.oid.as_deref(), moved.peeled_oid.as_deref());
            let state = state.append_linked(name, oid, peeled, &run, &history)?;
            states.insert(name, state.clone());
            step.heads.insert(name, state);
        }
        step.replace_earlier(&mut steps);
        steps.push(step);
    }

    // Every run has to be stored before a head names it, directly or in a page.
    let uploads = objects.into_iter().map(|(hash, body)| async move {
        let path = router.capsule_path(&hash);
        let store = router.store();
        writes.take(store.put_direct_capsule(&path, body)).await
    });
    stream::iter(uploads)
        .buffer_unordered(UPLOAD_CONCURRENCY)
        .try_for_each(|_| std::future::ready(Ok(())))
        .await?;
    for steps in rounds(steps) {
        let mut work = Vec::with_capacity(steps.len());
        for step in steps {
            let mut heads = Vec::with_capacity(step.heads.len());
            for (name, state) in step.heads {
                let original = origins.remove(name).ok_or_else(|| lost(name))?;
                let candidate = original.head.commit(state)?;
                heads.push(PreparedRefHead {
                    original,
                    candidate,
                });
            }
            work.push(Box::pin(show(router, heads, writes)));
        }
        // Finish every write that started. Dropping one loses its outcome.
        let results = stream::iter(work)
            .buffer_unordered(REF_CONCURRENCY)
            .collect::<Vec<_>>()
            .await;
        for heads in results.into_iter().collect::<Result<Vec<_>>>()? {
            origins.extend(heads);
        }
    }
    Ok(origins)
}

fn lost(name: &str) -> WriteError {
    WriteError::Internal(format!("installation lost the state of {name}"))
}

/// Find the origin's head of one ref, and how many transactions of `chain` it includes.
async fn locate(
    router: &StoreLayout<Store>,
    root: &RepositoryRoot,
    name: &str,
    chain: &Chain<'_>,
    known: Option<RefHeadSnapshot>,
) -> Result<(RefHeadSnapshot, usize)> {
    let place = |origin: &RefHeadSnapshot| {
        let shown = origin.visible.transaction_id();
        let last = chain.transactions.iter().rposition(|id| shown == Some(id));
        match last {
            Some(last) => Some(last + 1),
            None => (chain.predecessor == shown).then_some(0),
        }
    };
    if let Some(origin) = known
        && let Some(place) = place(&origin)
    {
        return Ok((origin, place));
    }
    let captured = fetch_ref_head(router, name).await?;
    let origin = resolve_ref_head(router, root, name, captured, None).await?;
    let place = place(&origin).ok_or_else(|| ref_changed(router, name))?;
    Ok((origin, place))
}

/// Name the run of a group that carries `history`, and add what the origin must store.
async fn encode_run(
    group: Vec<Entry<'_>>,
    history: &RefHistory,
    objects: &mut Vec<(String, Bytes)>,
) -> Result<CapsulePointer> {
    if let [entry] = group.as_slice()
        && history.is_empty()
    {
        let leaf = entry.leaf.iter();
        objects.extend(leaf.map(|run| (run.hash().to_owned(), run.bytes().clone())));
        return Ok(entry.accepted.leaf.clone());
    }
    let runs = group.into_iter().filter_map(|entry| entry.leaf);
    let runs = runs.collect::<Vec<_>>();
    let history = history.clone();
    let run = tokio::task::spawn_blocking(move || CapsuleRun::linked(runs, history));
    let run = run.await??;
    objects.push((run.hash().to_owned(), run.bytes().clone()));
    run_pointer(&run)
}

/// Make the heads of one publication visible at once.
async fn show(
    router: &StoreLayout<Store>,
    mut heads: Vec<PreparedRefHead>,
    writes: &OriginWrites,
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
        let write = write_ref_head(router, &original, &candidate);
        let etag = writes.take(write).await?;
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
        let writes = Some(writes);
        let (_, written) = commit_record(router, record, heads, &[], None, None, writes).await?;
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
mod tests;
