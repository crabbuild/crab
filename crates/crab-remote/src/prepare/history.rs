//! How a branch grew before the repository recorded its first push.

use std::collections::BTreeMap;

use crab_git::receive_plan::{self, GraphLimits, ReceivePlanError, Received, ReceivedGraph};
use crab_metadata::{
    capsule_protocol::{CapturedVisibility, Closure},
    git_visibility::{GitVisibilityIndex, GitVisibilityStep},
};
use gix_hash::ObjectId;

use super::{Result, Source, evidence::Tip, raw, raw_oid};

/// Objects that the steps of one branch list at most. Every checkpoint of the
/// repository writes about 24 bytes for each.
const MAX_OBJECTS: usize = 256 * 1024;

/// How one branch grew before its first recorded push, commit by commit.
///
/// A push is described by its difference from tips whose complete closure is known.
/// The one that fills a repository leaves a single such tip. A branch that starts at
/// an older commit would then have to list its whole history, so these steps make
/// some of the older commits known as well.
///
/// Pass them to later preparations as [`super::Options::history`] until a checkpoint
/// has recorded them.
#[derive(Debug)]
pub struct BranchHistory {
    branch: String,
    newest: [u8; 20],
    /// From the oldest to the newest. Each one starts where the one before ends.
    steps: Vec<GitVisibilityStep>,
}

impl BranchHistory {
    /// Split the history of the branch that a repository's first push makes its default,
    /// or else of the one with the newest commit.
    pub(super) fn plan<R: Received>(
        received: &mut ReceivedGraph<'_, R>,
        tips: &[Tip<'_>],
        source: &mut Source<'_>,
        limits: GraphLimits,
    ) -> Result<Option<Self>> {
        let default = source.refs.unborn_head.as_deref();
        let mut branches = tips
            .iter()
            .filter(|tip| tip.update.name.starts_with("refs/heads/"));
        let is_default = |tip: &&Tip<'_>| Some(tip.update.name.as_str()) == default;
        // The other tips are in the order of their commits.
        let named = branches.clone().find(is_default);
        let Some(tip) = named.or_else(|| branches.next_back()) else {
            return Ok(None);
        };
        let cancel = source.reads.cancel;
        let steps =
            receive_plan::history_steps(received, tip.new, source, limits, MAX_OBJECTS, || {
                cancel.is_cancelled()
            });
        let steps = match steps {
            // The push itself needs none of them.
            Err(ReceivePlanError::Limit(_)) => return Ok(None),
            steps => steps?,
        };
        if steps.is_empty() {
            return Ok(None);
        }
        let steps = steps.into_iter().map(|step| {
            Ok(GitVisibilityStep {
                from: raw_oid(&step.from)?,
                to: raw_oid(&step.to)?,
                added: raw(&step.added)?,
            })
        });
        Ok(Some(Self {
            branch: tip.update.name.clone(),
            newest: raw_oid(&tip.new)?,
            steps: steps.collect::<Result<_>>()?,
        }))
    }

    /// How many objects the steps list. Each takes 20 bytes of memory.
    #[must_use]
    pub fn objects(&self) -> usize {
        self.steps.iter().map(|step| step.added.len()).sum()
    }

    /// The closure that the newest step leads to, if `proof` knows it.
    pub(super) fn start(&self, proof: &CapturedVisibility) -> Option<Closure> {
        proof.closure_of(&self.newest)
    }

    /// Let a push build on the older tips. `closure` is what [`Self::start`] found.
    pub(super) fn learn(&self, proof: &mut CapturedVisibility, mut closure: Closure) -> Result<()> {
        for step in self.steps.iter().rev() {
            closure = proof.plan(step.from, Some(closure), Vec::new(), step.added.clone())?;
        }
        Ok(())
    }

    /// Record the steps in the evidence of a checkpoint that shows `refs`.
    ///
    /// They only fit while everything since the first push is recorded too. A branch
    /// that was rewritten has lost its earlier steps anyway.
    pub(crate) fn record(
        &self,
        index: &mut GitVisibilityIndex,
        refs: &BTreeMap<String, String>,
    ) -> bool {
        let tip = refs.get(&self.branch);
        let tip = tip.and_then(|tip| ObjectId::from_hex(tip.as_bytes()).ok());
        let tip = tip.and_then(|tip| raw_oid(&tip).ok());
        tip.is_some_and(|tip| index.record_earlier_steps(&self.branch, &tip, &self.steps))
    }
}
