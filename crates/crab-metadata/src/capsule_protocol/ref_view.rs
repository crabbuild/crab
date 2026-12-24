//! Shared captured ref values and transaction ordering for Git and catalog readers.
use crate::capsule_protocol::{
    CapsuleControl, CapsulePointer, CapsuleRefHead, CapsuleRefState, RepositoryRoot,
    VisibilityReconciliation,
};
use crate::error::{MetadataError, Result};
use std::{
    borrow::Borrow,
    collections::{BTreeMap, BTreeSet},
};

/// Visible ref values, publication positions and immutable frontiers for one capture.
pub struct VisibleRefHeads {
    pub refs: BTreeMap<String, String>,
    pub peeled_refs: BTreeMap<String, String>,
    pub transactions: BTreeMap<String, String>,
    /// First uncompacted transaction offset and its ordered physical runs per ref.
    pub frontiers: BTreeMap<String, (usize, Vec<CapsulePointer>)>,
    pub pointers: Vec<CapsulePointer>,
    /// Distinct logical transactions not covered by the captured checkpoint.
    pub capsule_count: u64,
}

/// Materialize only ref-head metadata from one epoch-filtered stable capture.
pub fn materialize_visible_ref_heads(
    root: &RepositoryRoot,
    heads: &[impl Borrow<CapsuleRefHead>],
    active: &BTreeSet<String>,
) -> Result<VisibleRefHeads> {
    materialize(root, heads, active, false)
}

/// Advertised values only. An unexpanded page cannot prove run counts or reachability.
pub struct RefTips {
    pub refs: BTreeMap<String, String>,
    pub peeled_refs: BTreeMap<String, String>,
    pub transactions: BTreeMap<String, String>,
}

/// Resolve advertised tips without reading linked history, even if a capture holds
/// it. The writer must recheck each edited checkpoint boundary before the
/// conditional update.
pub fn materialize_ref_tips(
    root: &RepositoryRoot,
    heads: &[impl Borrow<CapsuleRefHead>],
    active: &BTreeSet<String>,
) -> Result<RefTips> {
    let view = materialize(root, heads, active, true)?;
    Ok(RefTips {
        refs: view.refs,
        peeled_refs: view.peeled_refs,
        transactions: view.transactions,
    })
}

fn materialize(
    root: &RepositoryRoot,
    heads: &[impl Borrow<CapsuleRefHead>],
    active: &BTreeSet<String>,
    tips_only: bool,
) -> Result<VisibleRefHeads> {
    let mut refs = root.refs().clone();
    let mut peeled_refs = root.peeled_refs().clone();
    let mut transactions = BTreeMap::new();
    let mut frontiers = BTreeMap::new();
    let mut pointers = root.capsule_frontier().to_vec();
    let mut by_hash = root
        .capsule_frontier()
        .iter()
        .enumerate()
        .map(|(index, pointer)| (pointer.hash(), index))
        .collect::<BTreeMap<_, _>>();
    // A physical run may retain a checkpointed prefix. Count only selected
    // transactions, deduplicating publications shared by several ref heads.
    let mut pending = root
        .capsule_frontier()
        .iter()
        .flat_map(CapsulePointer::transaction_ids)
        .map(String::as_str)
        .collect::<BTreeSet<_>>();
    for head in heads.iter().map(Borrow::borrow) {
        let state = head.visible(active);
        if state.transaction_id().is_some() && root.linked_refs() != state.is_linked() {
            return Err(frontier_contract(
                "ref history does not match the root format",
            ));
        }
        if let Some(transaction_id) = state.transaction_id() {
            transactions.insert(head.ref_name().to_owned(), transaction_id.to_owned());
        }
        if state.transaction_id()
            == root
                .compacted_ref_transactions()
                .get(head.ref_name())
                .map(String::as_str)
        {
            continue;
        }
        match state.oid() {
            Some(oid) => {
                refs.insert(head.ref_name().to_owned(), oid.to_owned());
                match state.peeled_oid() {
                    Some(peeled) => {
                        peeled_refs.insert(head.ref_name().to_owned(), peeled.to_owned());
                    }
                    None => {
                        peeled_refs.remove(head.ref_name());
                    }
                }
            }
            None => {
                refs.remove(head.ref_name());
                peeled_refs.remove(head.ref_name());
            }
        }
        if tips_only && root.linked_refs() {
            continue;
        }
        if state.needs_history() {
            return Err(frontier_contract("unresolved ref history"));
        }
        for pointer in state.frontier() {
            match by_hash.get(pointer.hash()) {
                Some(&index) if &pointers[index] != pointer => {
                    return Err(corrupt_path(
                        "capsule-protocol ref heads",
                        "capsule run identity has conflicting authenticated metadata",
                    ));
                }
                Some(_) => {}
                None => {
                    by_hash.insert(pointer.hash(), pointers.len());
                    pointers.push(pointer.clone());
                }
            }
        }
        let start = frontier_start(root, head.ref_name(), state)?;
        pending.extend(transactions_of(state).skip(start).map(String::as_str));
        frontiers.insert(
            head.ref_name().to_owned(),
            (start, state.frontier().to_vec()),
        );
    }
    Ok(VisibleRefHeads {
        refs,
        peeled_refs,
        transactions,
        frontiers,
        pointers,
        capsule_count: u64::try_from(pending.len())
            .map_err(|_| internal("capsule frontier count overflowed"))?,
    })
}

fn transactions_of(state: &CapsuleRefState) -> impl Iterator<Item = &String> {
    let frontier = state.frontier().iter();
    frontier.flat_map(CapsulePointer::transaction_ids)
}

/// Count the leading frontier transactions that the root's checkpoint holds.
///
/// Pointers commit to exact ordered transaction IDs; both run loaders verify that
/// binding. Resolve the checkpoint offset once for all readers.
fn frontier_start(root: &RepositoryRoot, name: &str, state: &CapsuleRefState) -> Result<usize> {
    let known = state.checkpoint_transaction_id();
    let Some(compacted) = root.compacted_ref_transactions().get(name) else {
        return match known {
            None => Ok(0),
            Some(_) => Err(frontier_contract(format!(
                "ref {name} names a checkpoint absent from the repository root"
            ))),
        };
    };
    match transactions_of(state).position(|id| id == compacted) {
        Some(index) => Ok(index + 1),
        None if known == Some(compacted) => Ok(0),
        None => Err(frontier_contract(format!(
            "ref {name} does not extend its compacted transaction"
        ))),
    }
}

/// One ref whose history a later capture extended.
pub struct ExtendedRef<'a> {
    pub name: &'a str,
    pub state: &'a CapsuleRefState,
    /// Runs behind those that the earlier capture shows for this ref.
    pub added: &'a [CapsulePointer],
    /// Distinct transactions of the ref that its checkpoint does not cover.
    pub pending: u32,
    /// How many transactions of `added` the checkpoint already covers.
    covered: usize,
}

impl<'a> ExtendedRef<'a> {
    pub(super) fn new(
        root: &RepositoryRoot,
        name: &'a str,
        previous: Option<&CapsuleRefState>,
        state: &'a CapsuleRefState,
    ) -> Option<Self> {
        let compacted = root.compacted_ref_transactions().get(name);
        let is_pending =
            |state: &&CapsuleRefState| state.transaction_id() != compacted.map(String::as_str);
        if state.transaction_id().is_none()
            || !is_pending(&state)
            || root.linked_refs() != state.is_linked()
            || state.needs_history()
        {
            return None;
        }
        let previous = previous.filter(is_pending);
        let shown = previous.map_or(&[][..], CapsuleRefState::frontier);
        let added = state.frontier().strip_prefix(shown)?;
        let start = frontier_start(root, name, state).ok()?;
        if added.is_empty()
            || previous.is_some_and(|state| frontier_start(root, name, state).ok() != Some(start))
        {
            return None;
        }
        // A history that returns to a transaction has no order.
        let mut new = BTreeSet::new();
        for id in added.iter().flat_map(CapsulePointer::transaction_ids) {
            if !new.insert(id) {
                return None;
            }
        }
        let mut before = 0_usize;
        for id in shown.iter().flat_map(CapsulePointer::transaction_ids) {
            if new.contains(id) {
                return None;
            }
            before += 1;
        }
        Some(Self {
            name,
            state,
            added,
            pending: u32::try_from(before + new.len() - start).ok()?,
            covered: start.saturating_sub(before),
        })
    }

    /// Transactions that the later capture adds to the ref, in publication order.
    pub fn transactions(&self) -> impl Iterator<Item = &'a str> + use<'a> {
        self.added
            .iter()
            .flat_map(CapsulePointer::transaction_ids)
            .skip(self.covered)
            .map(String::as_str)
    }
}

/// Order selected controls while advancing one captured state over each of them.
///
/// `refs`, `peeled` and `visibility` describe the state that the pending controls
/// extend. A predecessor outside `pending` is already part of that state.
pub async fn order_ref_controls(
    refs: &mut BTreeMap<String, String>,
    peeled: &mut BTreeMap<String, String>,
    visibility: &mut VisibilityReconciliation,
    predecessors: &BTreeMap<String, BTreeSet<String>>,
    pending: BTreeMap<String, CapsuleControl>,
) -> Result<Vec<CapsuleControl>> {
    visibility.keep_bases(pending.values(), refs)?;
    // Positions keep the ascending transaction order. Count what each control
    // waits for: rescanning the rest per step is quadratic in a busy frontier.
    let (ids, mut controls): (Vec<_>, Vec<_>) = pending
        .into_iter()
        .map(|(id, control)| (id, Some(control)))
        .unzip();
    let mut waits = vec![0_usize; ids.len()];
    let mut followers = vec![Vec::new(); ids.len()];
    for (position, id) in ids.iter().enumerate() {
        for required in predecessors.get(id).into_iter().flatten() {
            if let Ok(required) = ids.binary_search(required) {
                waits[position] += 1;
                followers[required].push(position);
            }
        }
    }
    let mut unblocked = (0..ids.len())
        .filter(|position| waits[*position] == 0)
        .collect::<BTreeSet<_>>();
    let mut ordered = Vec::with_capacity(ids.len());
    while ordered.len() < ids.len() {
        let mut ready = None;
        for &position in &unblocked {
            if let Some(control) = &controls[position]
                && visibility.ready(control, refs).await?
            {
                ready = Some(position);
                break;
            }
        }
        let position = ready.ok_or_else(|| {
            corrupt_path(
                "capsule-protocol ref heads",
                "capsule ref history is cyclic or does not extend the compacted root",
            )
        })?;
        let control = controls[position]
            .take()
            .ok_or_else(|| internal("ready capsule control disappeared"))?;
        apply_control_refs(&control, refs, peeled)?;
        visibility.apply(&control).await?;
        ordered.push(control);
        unblocked.remove(&position);
        for &follower in &followers[position] {
            waits[follower] -= 1;
            if waits[follower] == 0 {
                unblocked.insert(follower);
            }
        }
    }
    visibility.drop_bases();
    Ok(ordered)
}

/// Return the refs as they were before `transactions`, which led to `refs` in
/// this order.
pub fn refs_before<'a>(
    refs: &BTreeMap<String, String>,
    transactions: impl DoubleEndedIterator<Item = &'a super::CapsuleTransaction>,
) -> BTreeMap<String, String> {
    let mut refs = refs.clone();
    for edit in transactions
        .rev()
        .flat_map(|transaction| transaction.edits())
    {
        match edit.expected_old() {
            Some(old) => refs.insert(edit.ref_name().to_owned(), old.to_owned()),
            None => refs.remove(edit.ref_name()),
        };
    }
    refs
}

/// Apply expected-old-checked ref edits to captured ref and peeled-ref maps.
pub fn apply_control_refs(
    capsule: &CapsuleControl,
    refs: &mut BTreeMap<String, String>,
    peeled_refs: &mut BTreeMap<String, String>,
) -> Result<()> {
    for edit in capsule.transaction().edits() {
        if refs.get(edit.ref_name()).map(String::as_str) != edit.expected_old() {
            return Err(corrupt_path(
                "capsule-protocol ref heads",
                "capsule expected-old ref does not match its parent state",
            ));
        }
        match edit.new_oid() {
            Some(oid) => {
                refs.insert(edit.ref_name().to_owned(), oid.to_owned());
                match edit.peeled_oid() {
                    Some(peeled) => {
                        peeled_refs.insert(edit.ref_name().to_owned(), peeled.to_owned());
                    }
                    None => {
                        peeled_refs.remove(edit.ref_name());
                    }
                }
            }
            None => {
                refs.remove(edit.ref_name());
                peeled_refs.remove(edit.ref_name());
            }
        }
    }
    Ok(())
}

fn internal(reason: impl Into<String>) -> MetadataError {
    MetadataError::Internal(reason.into())
}

fn corrupt_path(path: impl Into<String>, reason: impl Into<String>) -> MetadataError {
    MetadataError::CorruptObject {
        path: path.into(),
        reason: reason.into(),
    }
}

/// Selected root controls and ref-frontier dependencies before visibility reconciliation.
pub struct RefControlFrontiers {
    pub root_controls: Vec<CapsuleControl>,
    pub required: BTreeSet<String>,
    pub predecessors: BTreeMap<String, BTreeSet<String>>,
    pub counts: BTreeMap<String, u32>,
}

/// Resolve captured frontier offsets into verified physical run occurrences.
///
/// `runs` holds the controls of every run that the frontiers name, by run hash.
pub fn select_ref_control_frontiers(
    root: &RepositoryRoot,
    ref_frontiers: &BTreeMap<String, (usize, Vec<CapsulePointer>)>,
    runs: &BTreeMap<&str, &[CapsuleControl]>,
) -> Result<RefControlFrontiers> {
    let mut required_transactions = BTreeSet::new();
    let mut transaction_predecessors = BTreeMap::<String, BTreeSet<String>>::new();
    let mut ref_capsule_counts = BTreeMap::new();
    for (ref_name, (start, frontier)) in ref_frontiers {
        let transaction_ids = frontier
            .iter()
            .map(|pointer| {
                runs.get(pointer.hash())
                    .ok_or_else(|| internal("loaded capsule run control disappeared"))
            })
            .collect::<Result<Vec<_>>>()?
            .into_iter()
            .flat_map(|capsules| capsules.iter().map(CapsuleControl::transaction_id))
            .collect::<Vec<_>>();
        let required = transaction_ids.get(*start..).ok_or_else(|| {
            corrupt_path(
                "capsule-protocol ref heads",
                "captured frontier offset exceeds its validated transaction count",
            )
        })?;
        ref_capsule_counts.insert(
            ref_name.clone(),
            u32::try_from(required.len()).map_err(|_| internal("ref capsule count overflowed"))?,
        );
        required_transactions.extend(
            required
                .iter()
                .map(|transaction_id| (*transaction_id).to_owned()),
        );
        for pair in required.windows(2) {
            transaction_predecessors
                .entry(pair[1].to_owned())
                .or_default()
                .insert(pair[0].to_owned());
        }
    }
    let mut root_capsules = Vec::new();
    let mut root_capsule_identities = BTreeMap::new();
    for pointer in root.capsule_frontier() {
        let capsules = runs
            .get(pointer.hash())
            .ok_or_else(|| internal("loaded root capsule run control disappeared"))?;
        for capsule in *capsules {
            match root_capsule_identities.get(capsule.transaction_id()) {
                Some(existing) if existing != capsule => {
                    return Err(corrupt_path(
                        "capsule-protocol root frontier",
                        "transaction identity names conflicting capsules",
                    ));
                }
                Some(_) => {}
                None => {
                    root_capsule_identities
                        .insert(capsule.transaction_id().to_owned(), capsule.clone());
                    root_capsules.push(capsule.clone());
                }
            }
        }
    }

    Ok(RefControlFrontiers {
        root_controls: root_capsules,
        required: required_transactions,
        predecessors: transaction_predecessors,
        counts: ref_capsule_counts,
    })
}

/// Deduplicate only the journal transactions required by the captured ref frontiers.
pub fn select_ref_journal_controls(
    root: &RepositoryRoot,
    required: &BTreeSet<String>,
    runs: &BTreeMap<&str, &[CapsuleControl]>,
) -> Result<BTreeMap<String, CapsuleControl>> {
    let root_transactions = root
        .capsule_frontier()
        .iter()
        .flat_map(|pointer| pointer.transaction_ids().iter().cloned())
        .collect::<BTreeSet<_>>();
    let mut journal_capsules = BTreeMap::new();
    for capsules in runs.values() {
        for capsule in *capsules {
            if root_transactions.contains(capsule.transaction_id())
                || !required.contains(capsule.transaction_id())
            {
                continue;
            }
            match journal_capsules.get(capsule.transaction_id()) {
                Some(existing) if existing != capsule => {
                    return Err(corrupt_path(
                        "capsule-protocol ref heads",
                        "transaction identity names conflicting capsules",
                    ));
                }
                Some(_) => {}
                None => {
                    journal_capsules.insert(capsule.transaction_id().to_owned(), capsule.clone());
                }
            }
        }
    }

    Ok(journal_capsules)
}

fn frontier_contract(reason: impl Into<String>) -> MetadataError {
    MetadataError::CapsuleContract {
        record: "stored root",
        reason: reason.into(),
    }
}
