//! Describe what a ref's new tip reaches as changes to a closure that is known.
//!
//! A closure is everything that one commit or tag reaches. It never changes, so
//! any tip that the repository ever recorded can end a walk, whichever ref it was.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use crab_git::receive_plan::{
    self, GraphLimits, Received, ReceivedGraph, RefUpdate, VisibilitySource,
};
use crab_metadata::{capsule_protocol::Closure, git_visibility::GitVisibilityEdit};
use gix_hash::ObjectId;

use super::{Error, QUESTION, Result, Source, SourceResult, raw};

/// Steps of one search for recorded tips beneath a push, and the commits that it
/// may pass. What it misses is walked.
const SEARCH_ROUNDS: usize = 32;
const PASSED_COMMITS: usize = 256;

/// Refs that the search asks whether they reach a commit.
const ASKED_REFS: usize = 16;

/// Closures that one walk ends at. Each adds a question to every level of it.
const MAX_PRIORS: usize = 16;

/// Changes to a ref's own closure that spare it a closure borrowed from another ref.
const FEW_CHANGES: usize = 4 * 1024;

/// Work to compare two closures. Beyond that, evidence lists everything instead.
const COMPARED_OBJECTS: u64 = 64 * 1024;
const COMPARED_BYTES: u64 = 8 * 1024 * 1024;

/// A committed tip and everything that it reaches.
#[derive(Clone, Copy)]
pub(super) struct Known {
    pub(super) tip: ObjectId,
    closure: Closure,
}

/// Evidence for one new tip, and the ref whose closure it borrows.
pub(super) struct Described {
    pub(super) edit: GitVisibilityEdit,
    pub(super) lender: Option<String>,
}

struct Changes {
    gained: Vec<ObjectId>,
    lost: Vec<ObjectId>,
}

impl Changes {
    fn len(&self) -> usize {
        self.gained.len() + self.lost.len()
    }
}

pub(super) fn hex(oids: Vec<ObjectId>) -> Vec<String> {
    oids.into_iter().map(|oid| oid.to_string()).collect()
}

impl Source<'_> {
    /// The current tip of `name` with its closure.
    pub(super) fn known(&self, name: &str) -> Option<Known> {
        let closure = self.proof.as_ref()?.closure(name)?;
        let tip = *self.base.get(name)?;
        Some(Known { tip, closure })
    }

    /// Tell which objects `known` reaches.
    pub(super) fn in_closure(&self, known: Known, oids: &[ObjectId]) -> Result<Vec<bool>> {
        let Some(proof) = &self.proof else {
            return Ok(vec![false; oids.len()]);
        };
        let mut found = Vec::with_capacity(oids.len());
        for oids in oids.chunks(QUESTION) {
            found.extend(self.wait(proof.contains_in(known.closure, &raw(oids)?))?);
        }
        Ok(found)
    }

    /// Find the recorded tips where a walk from `new` can end.
    ///
    /// None of them reaches another one. `kept` is the ref's own tip if `new`
    /// reaches it. A new or rebased branch usually starts at a commit that some
    /// branch once pointed at, or a few commits after one.
    pub(super) fn nearest_tips<R: Received>(
        &mut self,
        received: &mut ReceivedGraph<'_, R>,
        name: &str,
        new: ObjectId,
        kept: Option<Known>,
        limits: GraphLimits,
    ) -> Result<Vec<Known>> {
        let cancel = self.cancel;
        let cancelled = || cancel.is_cancelled();
        let mut open = received.frontier(new, limits.max_graph_steps, cancelled)?;
        let mut found = Vec::from_iter(kept);
        self.drop_reached(&found, &mut open)?;
        if open.is_empty() {
            return Ok(found);
        }
        let mut tips = self.recorded_tips();
        let mut passed = BTreeSet::new();
        let mut may_recall = true;
        for _ in 0..SEARCH_ROUNDS {
            found.extend(known_among(&open, &tips));
            self.drop_reached(&found, &mut open)?;
            if open.is_empty() || passed.len() > PASSED_COMMITS {
                break;
            }
            may_recall = may_recall && self.recall(name, &open)?;
            if may_recall {
                tips = self.recorded_tips();
                found.extend(known_among(&passed, &tips));
                // Look at the newer steps before reading older ones.
                may_recall = false;
                continue;
            }
            may_recall = true;
            passed.extend(&open);
            open = received.earlier_history(open, self, limits, cancelled)?;
            open.retain(|oid| !passed.contains(oid));
        }
        self.farthest(found)
    }

    /// Every tip whose closure is known, also of refs that moved on.
    fn recorded_tips(&self) -> HashMap<ObjectId, Closure> {
        let proof = self.proof.iter();
        proof
            .flat_map(|proof| proof.tips())
            .map(|(tip, closure)| (ObjectId::Sha1(tip), closure))
            .collect()
    }

    /// Learn older tips of a ref that reaches some of `oids`, if there are more.
    fn recall(&mut self, name: &str, oids: &BTreeSet<ObjectId>) -> Result<bool> {
        let oids = oids.iter().copied().collect::<Vec<_>>();
        let refs = self.likely.iter().copied();
        let refs = [name]
            .into_iter()
            .chain(refs)
            .chain(self.base.keys().map(String::as_str));
        let mut holder = None;
        for name in refs.take(ASKED_REFS) {
            if self.in_ref(name, &oids)?.contains(&true) {
                holder = Some(name.to_owned());
                break;
            }
        }
        let Some(name) = holder else {
            return Ok(false);
        };
        let Some(mut proof) = self.proof.take() else {
            return Ok(false);
        };
        let recalled = self.wait(Arc::make_mut(&mut proof).recall(&name));
        self.proof = Some(proof);
        recalled
    }

    fn drop_reached(&self, known: &[Known], open: &mut BTreeSet<ObjectId>) -> Result<()> {
        for known in known {
            let asked = open.iter().copied().collect::<Vec<_>>();
            let reached = self.in_closure(*known, &asked)?;
            for (oid, _) in asked.iter().zip(reached).filter(|(_, reached)| *reached) {
                open.remove(oid);
            }
        }
        Ok(())
    }

    /// Keep the tips that no other one reaches.
    fn farthest(&self, mut tips: Vec<Known>) -> Result<Vec<Known>> {
        tips.sort_unstable_by_key(|known| known.tip);
        tips.dedup_by_key(|known| known.tip);
        if tips.len() > 1 {
            let oids = tips.iter().map(|known| known.tip).collect::<Vec<_>>();
            let mut is_reached = vec![false; tips.len()];
            for (index, known) in tips.iter().enumerate() {
                if is_reached[index] {
                    continue;
                }
                let reached = self.in_closure(*known, &oids)?;
                for (other, reached) in reached.into_iter().enumerate() {
                    is_reached[other] |= reached && other != index;
                }
            }
            let mut is_reached = is_reached.into_iter();
            tips.retain(|_| is_reached.next() == Some(false));
        }
        tips.truncate(MAX_PRIORS);
        Ok(tips)
    }

    /// Describe everything that `new` reaches: `added`, and what the priors reach.
    pub(super) fn describe<R: Received>(
        &mut self,
        received: &mut ReceivedGraph<'_, R>,
        update: &RefUpdate,
        new: ObjectId,
        added: Vec<ObjectId>,
        borrow_closures: bool,
        limits: GraphLimits,
    ) -> Result<Described> {
        let mut best = None;
        if let Some(own) = update.old.and(self.known(&update.name)) {
            let changes = self.changes(received, own, &added, limits)?;
            best = changes.map(|changes| (changes, own.tip, None));
        }
        // A borrowed closure ties two refs together, so a small change goes without.
        let is_small = best
            .as_ref()
            .is_some_and(|(changes, ..)| changes.len() <= FEW_CHANGES);
        if borrow_closures
            && !is_small
            && let Some((name, lender)) = self.lender(&update.name)
            && let Some(changes) = self.changes(received, lender, &added, limits)?
            && best
                .as_ref()
                .is_none_or(|(best, ..)| changes.len() < best.len())
        {
            best = Some((changes, lender.tip, Some(name)));
        }
        let Some((changes, tip, lender)) = best else {
            // Another ref can disappear before this evidence is read, so nothing
            // here may depend on it.
            let objects = self.everything(added, limits.max_graph_steps)?;
            let old = update.old.map(|oid| oid.to_string());
            return Ok(Described {
                edit: GitVisibilityEdit::from_replacement_objects(
                    old,
                    new.to_string(),
                    hex(objects),
                ),
                lender: None,
            });
        };
        let (gained, lost) = (hex(changes.gained), hex(changes.lost));
        let tip = Some(tip.to_string());
        Ok(Described {
            edit: GitVisibilityEdit::from_delta_objects(tip, new.to_string(), gained, lost),
            lender,
        })
    }

    /// Another ref whose current closure is near to what the priors reach.
    fn lender(&self, borrower: &str) -> Option<(String, Known)> {
        let mut current = self.priors.iter().filter_map(|prior| {
            let name = self.tips.get(&prior.tip)?;
            Some((*name, *prior))
        });
        let (name, known) = match current.next() {
            Some(current) => current,
            None => {
                let prior = self.priors.first()?;
                let (name, _) = self
                    .proof
                    .as_ref()?
                    .nearest_ref(prior.closure, &self.likely)?;
                (name, self.known(name)?)
            }
        };
        (name != borrower).then(|| (name.to_owned(), known))
    }

    /// Compare what `new` reaches with what `base` reaches, unless that takes too long.
    fn changes<R: Received>(
        &mut self,
        received: &mut ReceivedGraph<'_, R>,
        base: Known,
        added: &[ObjectId],
        limits: GraphLimits,
    ) -> Result<Option<Changes>> {
        let priors = self.priors.clone();
        let is_kept = priors.iter().any(|prior| prior.tip == base.tip);
        let mut gained = added.to_vec();
        if !is_kept || priors.len() > 1 {
            for prior in priors.iter().filter(|prior| prior.tip != base.tip) {
                let Some(objects) = self.beyond(received, *prior, &[base], limits)? else {
                    return Ok(None);
                };
                gained.extend(objects);
            }
            gained.sort_unstable();
            gained.dedup();
            let mut held = self.in_closure(base, &gained)?.into_iter();
            gained.retain(|_| held.next() == Some(false));
        }
        let mut lost = Vec::new();
        if !is_kept {
            let Some(objects) = self.beyond(received, base, &priors, limits)? else {
                return Ok(None);
            };
            lost = objects;
            lost.retain(|oid| added.binary_search(oid).is_err());
        }
        Ok(Some(Changes { gained, lost }))
    }

    /// List what `known` reaches and none of `others` does, unless that takes too long.
    fn beyond<R: Received>(
        &mut self,
        received: &mut ReceivedGraph<'_, R>,
        known: Known,
        others: &[Known],
        limits: GraphLimits,
    ) -> Result<Option<Vec<ObjectId>>> {
        let mut recorded = None;
        for other in others {
            let Some(proof) = &self.proof else { break };
            let missing = proof.missing(known.closure, other.closure, COMPARED_OBJECTS);
            recorded = self.wait(missing)?;
            if recorded.is_some() {
                break;
            }
        }
        if let Some(objects) = recorded {
            let mut objects = objects.into_iter().map(ObjectId::Sha1).collect::<Vec<_>>();
            // Recorded changes can name objects that a closure held already.
            for other in others {
                let mut held = self.in_closure(*other, &objects)?.into_iter();
                objects.retain(|_| held.next() == Some(false));
            }
            return Ok(Some(objects));
        }
        let limits = GraphLimits {
            max_graph_steps: limits.max_graph_steps.min(COMPARED_OBJECTS as usize),
            max_read_bytes: limits.max_read_bytes.min(COMPARED_BYTES),
            ..limits
        };
        let cancel = self.cancel;
        let priors = std::mem::replace(&mut self.priors, others.to_vec());
        let objects = receive_plan::beyond_priors(received, known.tip, self, limits, || {
            cancel.is_cancelled()
        });
        self.priors = priors;
        Ok(objects?)
    }

    fn everything(&mut self, added: Vec<ObjectId>, maximum: usize) -> Result<Vec<ObjectId>> {
        // Listing a closure reads the whole checkpoint, so later refs reuse it.
        self.load_checkpoint()?;
        let mut objects = added;
        for prior in &self.priors {
            // Evidence without a prior's objects would hide them from every reader.
            let proof = self
                .proof
                .as_ref()
                .ok_or(Error::Request("Visibility base has no captured proof"))?;
            let closure = self.wait(proof.objects_in(prior.closure))?;
            if closure.len() > maximum {
                return Err(Error::Request(
                    "Visibility base exceeds the graph object limit",
                ));
            }
            objects.extend(closure.into_iter().map(ObjectId::Sha1));
        }
        Ok(objects)
    }
}

impl VisibilitySource for Source<'_> {
    fn prior_tips(&self) -> Vec<ObjectId> {
        self.priors.iter().map(|prior| prior.tip).collect()
    }

    fn in_prior_closures(&mut self, oids: &[ObjectId]) -> SourceResult<Vec<bool>> {
        let mut found = vec![false; oids.len()];
        for prior in &self.priors {
            let open = (0..oids.len())
                .filter(|index| !found[*index])
                .collect::<Vec<_>>();
            let asked = open.iter().map(|index| oids[*index]).collect::<Vec<_>>();
            for (index, reached) in open.into_iter().zip(self.in_closure(*prior, &asked)?) {
                found[index] = reached;
            }
        }
        Ok(found)
    }
}

fn known_among<'a>(
    oids: &'a BTreeSet<ObjectId>,
    tips: &'a HashMap<ObjectId, Closure>,
) -> impl Iterator<Item = Known> + 'a {
    oids.iter().filter_map(|tip| {
        let closure = *tips.get(tip)?;
        Some(Known { tip: *tip, closure })
    })
}
