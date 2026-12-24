//! Format 2 stores a full page in the next run of the ref, keeping its lifetime
//! identical to that run's. A checkpoint cuts the chain at its exact transaction.
use super::*;
use std::collections::BTreeMap;

// Leave space for both states in a prepared multi-ref head.
const PAGE: usize = 3;
/// Runs that one page can hold. A run without a page joins the inline ones.
const MAX_INLINE: usize = 32;
const MAX_LEAVES: usize = MAX_CAPSULE_REF_FRONTIER * super::super::MAX_CAPSULES_PER_RUN;

/// Ordered predecessor pages included in one immutable publication.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefHistory(pub(in crate::capsule_protocol) BTreeMap<String, Vec<CapsulePointer>>);

impl RefHistory {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Move only full ref pages into the next authenticated run.
    pub fn include(&mut self, name: &str, state: &CapsuleRefState) {
        if state.prior.is_some() && state.frontier.len() >= PAGE {
            self.0.insert(name.to_owned(), state.frontier.clone());
        }
    }
}

impl CapsuleRefState {
    pub(super) fn validate_link(&self) -> Result<()> {
        if let Some(prior) = self.prior
            && (self.frontier.len() > MAX_INLINE
                || prior as usize + leaves(&self.frontier) > MAX_LEAVES
                || (prior != 0 && self.frontier.is_empty()))
        {
            return Err(contract_error(
                "invalid linked ref frontier or checkpoint required",
            ));
        }
        Ok(())
    }

    /// Whether this state belongs to a format-2 publication.
    pub fn is_linked(&self) -> bool {
        self.prior.is_some()
    }

    /// Upper bound on linked leaves since the head's last checkpoint.
    /// A newer checkpoint may cut the chain. Never use this hint for admission.
    #[must_use]
    pub fn linked_leaf_hint(&self) -> u64 {
        u64::from(self.prior.unwrap_or_default()) + leaves(&self.frontier) as u64
    }

    /// Whether the immutable predecessor pages still need to be captured.
    #[cfg(feature = "storage")]
    pub(in crate::capsule_protocol) fn needs_history(&self) -> bool {
        self.prior.is_some_and(|count| count > 0) && self.resolved.is_none()
    }

    /// Append one run without reading or rewriting prior Git data.
    ///
    /// The run moves the ref to `oid`. `history` is what the run itself carries.
    /// Without the page of this ref in it, the run joins the inline ones.
    pub fn append_linked(
        &self,
        name: &str,
        oid: Option<&str>,
        peeled_oid: Option<&str>,
        run: &CapsulePointer,
        history: &RefHistory,
    ) -> Result<Self> {
        let mut state = self.clone();
        state.resolved = None;
        let prior = state.prior.get_or_insert(0);
        if let Some(page) = history.0.get(name) {
            if *page != state.frontier {
                return Err(contract_error("run does not bind the previous ref page"));
            }
            *prior += leaves(page) as u32;
            state.frontier.clear();
        }
        state.frontier.push(run.clone());
        state.oid = oid.map(str::to_owned);
        state.peeled_oid = peeled_oid.map(str::to_owned);
        state.transaction_id = run.transaction_ids().last().cloned();
        validate_state(&state)?;
        Ok(state)
    }
}

/// Publications that these runs hold.
fn leaves(runs: &[CapsulePointer]) -> usize {
    runs.iter().map(|run| run.transaction_ids().len()).sum()
}

#[cfg(feature = "storage")]
use super::super::{CapsuleRunControl, RepositoryRoot};
#[cfg(feature = "storage")]
use crab_storage::{Store, StoreLayout};
#[cfg(feature = "storage")]
use std::{
    collections::HashMap,
    sync::{Arc, PoisonError},
};
#[cfg(feature = "storage")]
use tokio::sync::OnceCell;

#[cfg(feature = "storage")]
fn last_transaction(run: &CapsulePointer) -> Option<&str> {
    run.transaction_ids().last().map(String::as_str)
}

/// Pages that the refs of one capture have read, by the run that holds them.
///
/// Refs that move together have their pages in the same runs. Each of them would
/// otherwise read the same bytes.
#[cfg(feature = "storage")]
#[derive(Default)]
pub(in crate::capsule_protocol) struct HistoryPages(
    std::sync::Mutex<HashMap<String, Arc<OnceCell<RefHistory>>>>,
);

#[cfg(feature = "storage")]
impl HistoryPages {
    async fn page(
        &self,
        layout: &StoreLayout<Store>,
        name: &str,
        next: &CapsulePointer,
    ) -> Result<Vec<CapsulePointer>> {
        let history = {
            let mut pages = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            Arc::clone(pages.entry(next.hash().to_owned()).or_default())
        };
        let history = history
            .get_or_try_init(|| load_history(layout, next))
            .await?;
        let runs = history
            .0
            .get(name)
            .filter(|runs| (PAGE..=MAX_INLINE).contains(&runs.len()))
            .ok_or_else(|| corrupt("missing ref history page"))?;
        for run in runs {
            validate_capsule_pointer(run).map_err(as_corruption)?;
        }
        Ok(runs.clone())
    }
}

#[cfg(feature = "storage")]
async fn load_history(layout: &StoreLayout<Store>, next: &CapsulePointer) -> Result<RefHistory> {
    layout.retain_capsule(next.hash(), next.size()).await?;
    let path = layout.capsule_path(next.hash());
    let limit = super::super::run::MAX_RUN_FOOTER_BYTES as u64 + CapsuleRunControl::trailer_bytes();
    let start = next.control_offset().max(next.size().saturating_sub(limit));
    layout
        .store()
        .read_retained(&path, start..next.size(), |bytes| async move {
            let trailer = bytes
                .len()
                .saturating_sub(CapsuleRunControl::trailer_bytes() as usize);
            let range = CapsuleRunControl::footer_range(&bytes[trailer..], next)?;
            let offset = range
                .start
                .checked_sub(start)
                .filter(|_| bytes.len() as u64 == next.size() - start)
                .ok_or_else(|| corrupt("truncated history page"))?;
            let control = CapsuleRunControl::decode_footer(bytes.slice(offset as usize..), next)?;
            control.retain_bundle(layout).await?;
            Ok(control.history)
        })
        .await
}

#[cfg(feature = "storage")]
impl CapsuleRefState {
    /// Recover the verified runs behind `base` for exact physical byte accounting.
    pub async fn suffix(
        &self,
        layout: &StoreLayout<Store>,
        name: &str,
        base: Option<&str>,
    ) -> Result<Vec<CapsulePointer>> {
        self.suffix_through(&HistoryPages::default(), layout, name, base)
            .await
    }

    async fn suffix_through(
        &self,
        pages: &HistoryPages,
        layout: &StoreLayout<Store>,
        name: &str,
        base: Option<&str>,
    ) -> Result<Vec<CapsulePointer>> {
        if base.is_none() && self.checkpoint_transaction_id.is_some() {
            return Err(contract_error(
                "ref head names a checkpoint absent from the repository root",
            ));
        }
        if let Some((resolved, runs)) = &self.resolved
            && resolved.as_deref() == base
        {
            return Ok(runs.clone());
        }
        let mut remaining = self.prior.unwrap_or_default() as usize;
        let mut runs = self.frontier.iter().rev().cloned().collect::<Vec<_>>();
        let mut ids = std::collections::BTreeSet::new();
        let mut checked = 0;
        loop {
            for run in &runs[checked..] {
                if base.is_some() && last_transaction(run) == base {
                    runs.truncate(checked);
                    runs.reverse();
                    return Ok(runs);
                }
                for id in run.transaction_ids() {
                    // Publishers never rewrite a run that a head shows, so a
                    // checkpoint holds whole runs of the heads it captured.
                    if Some(id.as_str()) == base {
                        return Err(corrupt("checkpoint cuts through a ref history run"));
                    }
                    if !ids.insert(id.clone()) {
                        return Err(corrupt("ref history repeats a transaction"));
                    }
                }
                checked += 1;
            }
            if remaining == 0 {
                if self.checkpoint_transaction_id.as_deref() != base {
                    return Err(corrupt("ref history does not extend the checkpoint"));
                }
                runs.reverse();
                return Ok(runs);
            }
            let first = runs
                .last()
                .ok_or_else(|| corrupt("missing ref history anchor"))?;
            let mut previous = pages.page(layout, name, first).await?;
            while remaining > 0
                && let Some(run) = previous.pop()
            {
                remaining = remaining
                    .checked_sub(run.transaction_ids().len())
                    .ok_or_else(|| corrupt("ref history count cuts through a run"))?;
                runs.push(run);
            }
            // The checkpoint may have cut through the oldest retained page.
            if let Some(run) = previous.last()
                && last_transaction(run) != self.checkpoint_transaction_id.as_deref()
            {
                return Err(corrupt("partial ref page does not match its checkpoint"));
            }
        }
    }

    /// Rebase only when maintenance moved the captured checkpoint. The usual
    /// append needs the inline page alone, even after thousands of pushes.
    pub async fn linked_base(
        mut self,
        layout: &StoreLayout<Store>,
        root: &RepositoryRoot,
        name: &str,
    ) -> Result<Self> {
        let base = root.compacted_ref_transactions().get(name);
        if self.transaction_id.is_some() && self.prior.is_none() {
            return Err(corrupt("format 2 requires a linked ref head"));
        }
        if self.transaction_id.is_some() && self.checkpoint_transaction_id.as_ref() != base {
            let suffix = self.suffix(layout, name, base.map(String::as_str)).await?;
            let older = suffix.len().saturating_sub(self.frontier.len());
            self.prior = Some(leaves(&suffix[..older]) as u32);
            self.frontier = suffix[older..].to_vec();
            if self.frontier.is_empty() {
                self.transaction_id = None;
            }
        }
        self.prior.get_or_insert(0);
        self.checkpoint_transaction_id = base.cloned();
        validate_state(&self)?;
        Ok(self)
    }
}

#[cfg(feature = "storage")]
impl CapsuleRefHead {
    /// Show one ref of a logged publication right after `previous`.
    ///
    /// Its leaf may never become an object of its own, so readers of the log can
    /// use this head, but it must not reach the origin.
    pub fn accepted(
        root: &RepositoryRoot,
        previous: Option<&CapsuleRefState>,
        publication: &AcceptedPublication,
        moved: &AcceptedRef,
    ) -> Result<Self> {
        let base = root.compacted_ref_transactions().get(&moved.name);
        let earlier = match previous {
            Some(state) if state.transaction_id.as_ref() != base => {
                if state.checkpoint_transaction_id() != base.map(String::as_str)
                    || state.needs_history()
                {
                    return Err(contract_error("accepted ref extends unresolved history"));
                }
                state.frontier()
            }
            _ => &[],
        };
        let mut runs = Vec::with_capacity(earlier.len() + 1);
        runs.extend_from_slice(earlier);
        runs.push(publication.leaf.clone());
        let head = Self {
            version: REF_HEAD_VERSION,
            ref_name: moved.name.clone(),
            ref_epoch: publication.ref_epoch.clone(),
            committed: CapsuleRefState {
                oid: moved.oid.clone(),
                peeled_oid: moved.peeled_oid.clone(),
                checkpoint_transaction_id: base.cloned(),
                transaction_id: last_transaction(&publication.leaf).map(str::to_owned),
                frontier: vec![publication.leaf.clone()],
                prior: Some(leaves(earlier) as u32),
                resolved: Some((base.cloned(), runs)),
            },
            prepared: None,
            direct: None,
        };
        validate_head(&head)?;
        Ok(head)
    }

    /// Whether the visible version still needs its immutable predecessor pages.
    pub(in crate::capsule_protocol) fn lacks_history(
        &self,
        root: &RepositoryRoot,
        active: &std::collections::BTreeSet<String>,
    ) -> Result<bool> {
        let state = self.visible(active);
        if state.transaction_id.is_some() && root.linked_refs() != state.is_linked() {
            return Err(corrupt("ref history does not match the root format"));
        }
        let base = root.compacted_ref_transactions().get(&self.ref_name);
        Ok(root.linked_refs()
            && state.transaction_id.as_ref() != base
            && (state.needs_history() || state.checkpoint_transaction_id.as_ref() != base))
    }

    /// Expand only the visible version. Uncommitted and retired versions
    /// cannot keep a missing immutable page on the active read path.
    pub async fn resolve_history(
        &mut self,
        layout: &StoreLayout<Store>,
        root: &RepositoryRoot,
        active: &std::collections::BTreeSet<String>,
    ) -> Result<()> {
        self.resolve_history_through(&HistoryPages::default(), layout, root, active)
            .await
    }

    pub(in crate::capsule_protocol) async fn resolve_history_through(
        &mut self,
        pages: &HistoryPages,
        layout: &StoreLayout<Store>,
        root: &RepositoryRoot,
        active: &std::collections::BTreeSet<String>,
    ) -> Result<()> {
        if !self.lacks_history(root, active)? {
            return Ok(());
        }
        let state = match &mut self.prepared {
            Some(prepared) if active.contains(&prepared.activation_id) => &mut prepared.state,
            _ => &mut self.committed,
        };
        let base = root.compacted_ref_transactions().get(&self.ref_name);
        let runs = state
            .suffix_through(pages, layout, &self.ref_name, base.map(String::as_str))
            .await?;
        state.resolved = Some((base.cloned(), runs));
        Ok(())
    }
}
