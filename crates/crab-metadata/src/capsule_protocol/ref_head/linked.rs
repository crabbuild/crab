//! Format 2 stores a full page in the next leaf, keeping its lifetime identical
//! to that leaf's. A checkpoint cuts the chain at its exact transaction.
use super::*;
use std::collections::BTreeMap;

// Leave space for both states in a prepared multi-ref head.
const PAGE: usize = 3;
const MAX_LEAVES: usize = MAX_CAPSULE_REF_FRONTIER * super::super::MAX_CAPSULES_PER_RUN;

/// Ordered predecessor pages included in one immutable publication.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefHistory(pub(in crate::capsule_protocol) BTreeMap<String, Vec<CapsulePointer>>);

impl RefHistory {
    pub(in crate::capsule_protocol) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Move only full ref pages into the next authenticated run.
    pub fn include(&mut self, name: &str, state: &CapsuleRefState) {
        if state.prior.is_some() && state.frontier.len() == PAGE {
            self.0.insert(name.to_owned(), state.frontier.clone());
        }
    }
}

impl CapsuleRefState {
    pub(super) fn validate_link(&self) -> Result<()> {
        if let Some(prior) = self.prior
            && (self.frontier.len() > PAGE
                || prior as usize > MAX_LEAVES - self.frontier.len()
                || (prior != 0 && self.frontier.is_empty())
                || self.frontier.iter().any(|p| p.capsule_count() != 1))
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
        u64::from(self.prior.unwrap_or_default()) + self.frontier.len() as u64
    }

    /// Whether the immutable predecessor pages still need to be captured.
    #[cfg(feature = "storage")]
    pub(in crate::capsule_protocol) fn needs_history(&self) -> bool {
        self.prior.is_some_and(|count| count > 0) && self.resolved.is_none()
    }

    /// Extend `previous`'s complete run list by this state's own leaf.
    ///
    /// Only for a state that directly follows `previous` under `base`. Like
    /// `resolve_history`, this expands a state only when its inline page is not
    /// the whole suffix. An incomplete predecessor leaves it unresolved.
    #[cfg(feature = "storage")]
    pub(in crate::capsule_protocol) fn extend_history(
        &mut self,
        previous: &Self,
        base: Option<&String>,
    ) {
        if !self.needs_history() && self.checkpoint_transaction_id.as_ref() == base {
            return;
        }
        let mut runs = match &previous.resolved {
            _ if previous.transaction_id.as_ref() == base => Vec::new(),
            Some((resolved, runs)) if resolved.as_ref() == base => runs.clone(),
            None if !previous.needs_history()
                && previous.checkpoint_transaction_id.as_ref() == base =>
            {
                previous.frontier.clone()
            }
            _ => return,
        };
        runs.extend(self.frontier.last().cloned());
        self.resolved = Some((base.cloned(), runs));
    }

    /// Append one leaf without reading or rewriting prior Git data.
    pub fn append_linked(
        &self,
        edit: &super::super::CapsuleRefEdit,
        transaction: &str,
        leaf: &CapsulePointer,
        history: &RefHistory,
    ) -> Result<Self> {
        let mut state = self.clone();
        state.resolved = None;
        let prior = state.prior.get_or_insert(0);
        if state.frontier.len() == PAGE {
            if history.0.get(edit.ref_name()) != Some(&state.frontier) {
                return Err(contract_error("leaf does not bind the previous ref page"));
            }
            *prior += PAGE as u32;
            state.frontier.clear();
        }
        state.frontier.push(leaf.clone());
        state.oid = edit.new_oid().map(str::to_owned);
        state.peeled_oid = edit.peeled_oid().map(str::to_owned);
        state.transaction_id = Some(transaction.to_owned());
        validate_state(&state)?;
        Ok(state)
    }
}

#[cfg(feature = "storage")]
use super::super::{CapsuleRunControl, RepositoryRoot};
#[cfg(feature = "storage")]
use crab_storage::{Store, StoreLayout};

#[cfg(feature = "storage")]
async fn page(
    layout: &StoreLayout<Store>,
    name: &str,
    leaf: &CapsulePointer,
) -> Result<Vec<CapsulePointer>> {
    layout.retain_capsule(leaf.hash(), leaf.size()).await?;
    let path = layout.capsule_path(leaf.hash());
    let limit = super::super::run::MAX_RUN_FOOTER_BYTES as u64 + CapsuleRunControl::trailer_bytes();
    let start = leaf.control_offset().max(leaf.size().saturating_sub(limit));
    layout
        .store()
        .read_retained(&path, start..leaf.size(), |bytes| async move {
            let trailer = bytes
                .len()
                .saturating_sub(CapsuleRunControl::trailer_bytes() as usize);
            let range = CapsuleRunControl::footer_range(&bytes[trailer..], leaf)?;
            let offset = range
                .start
                .checked_sub(start)
                .filter(|_| bytes.len() as u64 == leaf.size() - start)
                .ok_or_else(|| corrupt("truncated history page"))?;
            let mut control =
                CapsuleRunControl::decode_footer(bytes.slice(offset as usize..), leaf)?;
            control.retain_bundle(layout).await?;
            let runs = control
                .history
                .0
                .remove(name)
                .filter(|runs| runs.len() == PAGE)
                .ok_or_else(|| corrupt("missing ref history page"))?;
            for run in &runs {
                validate_capsule_pointer(run).map_err(as_corruption)?;
                if run.capsule_count() != 1 {
                    return Err(corrupt("ref history must contain leaf runs"));
                }
            }
            Ok(runs)
        })
        .await
}

#[cfg(feature = "storage")]
impl CapsuleRefState {
    /// Recover the verified leaf suffix for exact physical byte accounting.
    pub async fn suffix(
        &self,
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
                let id = run
                    .transaction_ids()
                    .first()
                    .ok_or_else(|| corrupt("missing ref history transaction"))?;
                if Some(id.as_str()) == base {
                    runs.truncate(checked);
                    runs.reverse();
                    return Ok(runs);
                }
                if !ids.insert(id.clone()) {
                    return Err(corrupt("ref history repeats a transaction"));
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
            let previous = page(layout, name, first).await?;
            // The checkpoint may have cut through the oldest retained page.
            let take = remaining.min(PAGE);
            if take < PAGE
                && previous[PAGE - take - 1].transaction_ids().first()
                    != self.checkpoint_transaction_id.as_ref()
            {
                return Err(corrupt("partial ref page does not match its checkpoint"));
            }
            runs.extend(previous.into_iter().rev().take(take));
            remaining -= take;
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
            let inline = suffix.len().min(self.frontier.len());
            self.prior = Some((suffix.len() - inline) as u32);
            self.frontier = suffix[suffix.len() - inline..].to_vec();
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
    /// Carry `previous`'s resolved history into the head that directly follows it.
    pub(in crate::capsule_protocol) fn following(
        &self,
        previous: &CapsuleRefState,
        root: &RepositoryRoot,
    ) -> Self {
        let mut head = self.clone();
        let base = root.compacted_ref_transactions().get(&self.ref_name);
        head.committed.extend_history(previous, base);
        head
    }

    /// Expand only the visible version. Uncommitted and retired versions
    /// cannot keep a missing immutable page on the active read path.
    pub async fn resolve_history(
        &mut self,
        layout: &StoreLayout<Store>,
        root: &RepositoryRoot,
        active: &std::collections::BTreeSet<String>,
    ) -> Result<()> {
        let state = match &mut self.prepared {
            Some(prepared) if active.contains(&prepared.activation_id) => &mut prepared.state,
            _ => &mut self.committed,
        };
        if state.transaction_id.is_some() && root.linked_refs() != state.is_linked() {
            return Err(corrupt("ref history does not match the root format"));
        }
        let base = root.compacted_ref_transactions().get(&self.ref_name);
        if root.linked_refs()
            && state.transaction_id.as_ref() != base
            && (state.needs_history() || state.checkpoint_transaction_id.as_ref() != base)
        {
            let runs = state
                .suffix(layout, &self.ref_name, base.map(String::as_str))
                .await?;
            state.resolved = Some((base.cloned(), runs));
        }
        Ok(())
    }
}
