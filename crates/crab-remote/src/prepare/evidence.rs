//! Describe what a ref's new tip reaches as changes to a closure that is known.
//!
//! A closure is everything that one commit or tag reaches. It never changes, so
//! any tip that the repository ever recorded can end a walk, whichever ref it was.

use std::collections::BTreeSet;
use std::sync::Arc;

use crab_git::receive_plan::{
    self, GraphLimits, Peeled, Received, ReceivedGraph, RefUpdate, VisibilitySource,
};
use crab_metadata::{capsule_protocol::Closure, git_visibility::GitVisibilityEdit};
use gix_hash::ObjectId;

use super::{
    BranchHistory, Error, QUESTION, Result, Source, SourceResult, history::Line, raw, raw_oid,
};

/// Commits that a search for recorded tips beneath a push may pass. What it misses
/// is walked, and that walk needs the same commits first.
const PASSED_COMMITS: usize = 16 * 1024;

/// Lines of history that are read together. The last few can go on for long, so a
/// search beneath one of them reads itself what it still needs.
const MANY_LINES: usize = 16;

/// How often the searches of one push may ask for older tips without learning any,
/// and how many refs each question goes to.
pub(super) const MISSED_RECALLS: usize = 32;
const ASKED_REFS: usize = 16;

/// Closures that one walk ends at. Each adds a question to every level of it.
const MAX_PRIORS: usize = 16;

/// Changes to a known closure that make a search for a nearer one no use.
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

/// The new tip of one ref.
pub(super) struct Tip<'a> {
    pub(super) update: &'a RefUpdate,
    pub(super) new: ObjectId,
    /// Known only if the push brings other tips too and none recorded this one before.
    peeled: Option<Peeled>,
}

impl Tip<'_> {
    /// Describe a tip that builds on no known closure by all `objects` it reaches.
    pub(super) fn list(&self, objects: Vec<ObjectId>) -> Described {
        let closure = Description::all(objects);
        Described {
            edit: self.edit(&closure),
            lender: None,
            closure,
        }
    }

    fn edit(&self, closure: &Description) -> GitVisibilityEdit {
        let (old, new) = (self.update.old, self.new.to_string());
        let gained = hex(&closure.changes.gained);
        let Some(base) = closure.base else {
            let old = old.map(|oid| oid.to_string());
            return GitVisibilityEdit::from_replacement_objects(old, new, gained);
        };
        let (base, lost) = (base.tip, hex(&closure.changes.lost));
        GitVisibilityEdit {
            borrows: old != Some(base),
            ..GitVisibilityEdit::from_delta_objects(Some(base.to_string()), new, gained, lost)
        }
    }
}

/// Evidence for one new tip.
pub(super) struct Described {
    pub(super) edit: GitVisibilityEdit,
    /// Another ref whose closure the evidence borrows. It must not move before.
    pub(super) lender: Option<String>,
    pub(super) closure: Description,
}

/// A closure to build on, the changes to it, and the other ref that lends it.
type Base = (Known, Changes, Option<String>);

/// Whether a change to one of `bases` is so small that looking for others is no use.
fn is_small(bases: &[Base]) -> bool {
    let mut bases = bases.iter();
    bases.any(|(_, changes, _)| changes.len() <= FEW_CHANGES)
}

/// Exactly what a tip reaches: what `base` does, with the changes to it.
pub(super) struct Description {
    base: Option<Known>,
    changes: Changes,
}

impl Description {
    fn all(objects: Vec<ObjectId>) -> Self {
        let changes = Changes {
            gained: objects,
            lost: Vec::new(),
        };
        Self {
            base: None,
            changes,
        }
    }
}

/// Sorted objects.
struct Changes {
    gained: Vec<ObjectId>,
    lost: Vec<ObjectId>,
}

impl Changes {
    /// Tell how to get from one sorted list to another one.
    fn between(old: &[ObjectId], new: &[ObjectId]) -> Self {
        Self {
            gained: without(new, old),
            lost: without(old, new),
        }
    }

    fn len(&self) -> usize {
        self.gained.len() + self.lost.len()
    }
}

/// List the `objects` that `others` lacks. Both lists are sorted.
fn without(objects: &[ObjectId], others: &[ObjectId]) -> Vec<ObjectId> {
    let mut others = others.iter().peekable();
    let is_new = |oid: &&ObjectId| {
        while others.next_if(|other| other < oid).is_some() {}
        others.peek() != Some(oid)
    };
    objects.iter().filter(is_new).copied().collect()
}

fn hex(oids: &[ObjectId]) -> Vec<String> {
    oids.iter().map(ObjectId::to_string).collect()
}

impl Source<'_> {
    /// The current tip of `name` with its closure.
    pub(super) fn known(&self, name: &str) -> Option<Known> {
        let closure = self.proof.closure(name)?;
        let tip = *self.base.get(name)?;
        Some(Known { tip, closure })
    }

    /// Tell which objects `known` reaches.
    pub(super) fn in_closure(&self, known: Known, oids: &[ObjectId]) -> Result<Vec<bool>> {
        let mut found = Vec::with_capacity(oids.len());
        for oids in oids.chunks(QUESTION) {
            let raw = raw(oids)?;
            let read = self.proof.contains_in(known.closure, &raw);
            found.extend(self.reads.wait(read)?);
        }
        Ok(found)
    }

    /// Know all that the newest commit of `history` reaches, which this push brings.
    pub(super) fn fill(&mut self, history: Arc<BranchHistory>, closure: &[ObjectId]) -> Result<()> {
        let proof = Arc::make_mut(&mut self.proof);
        proof.plan(
            history.commit(history.end()),
            None,
            raw(closure)?,
            Vec::new(),
        )?;
        self.line = Some(Line::new(history, true));
        Ok(())
    }

    /// Where `commit` lies on the known line.
    fn place(&self, commit: &ObjectId) -> Option<usize> {
        self.line.as_ref()?.history.place(commit)
    }

    /// Whether `commit` lies on a line that this push itself brings.
    fn is_brought(&self, commit: &ObjectId) -> bool {
        let is_new = self.line.as_ref().is_some_and(|line| line.is_new);
        is_new && self.place(commit).is_some()
    }

    /// List the new tips so that each one can build on those before it.
    ///
    /// A ref changes little of what it had, so refs that had a tip come first. Then
    /// follow those on the known line, and the others from the oldest commit to the
    /// newest. Recorded tips go by the size of their closures instead, which takes no
    /// read. Any order is correct.
    pub(super) fn in_order<'u, R: Received>(
        &mut self,
        received: &mut ReceivedGraph<'_, R>,
        updates: &'u [RefUpdate],
        borrow_closures: bool,
        limits: GraphLimits,
    ) -> Result<Vec<Tip<'u>>> {
        let tips = updates.iter().filter_map(|update| {
            let new = update.new?;
            Some(Tip {
                update,
                new,
                peeled: None,
            })
        });
        let tips = tips.collect::<Vec<_>>();
        if tips.len() < 2 {
            return Ok(tips);
        }
        if tips.len() >= MANY_LINES {
            self.read_history(received, &tips, limits)?;
        }
        // The newest one on the line is described by a ref that lies near it, and each
        // older one by the one before. Without such a ref, the first one has to list
        // its whole history. So begin with the shortest, and list the rest only once.
        let has_lender = borrow_closures && self.line.as_ref().is_some_and(|line| !line.is_new);
        let cancel = self.reads.cancel;
        let cancelled = || cancel.is_cancelled();
        let mut ordered = Vec::with_capacity(tips.len());
        for mut tip in tips {
            let mut commit = Some(tip.new);
            let recorded = self.recorded(&tip.new);
            if recorded.is_none() {
                let peeled = received.peel(tip.new, self, limits, cancelled)?;
                commit = peeled.commit;
                tip.peeled = Some(peeled);
            }
            let place = commit.and_then(|commit| self.place(&commit));
            let along = place.map(|place| match has_lender {
                true => usize::MAX - place,
                false => place,
            });
            let unknown = commit.filter(|_| place.is_none() && tip.peeled.is_some());
            let written = match unknown {
                Some(commit) => Some(received.written(commit, self, limits, cancelled)?),
                None => None,
            };
            let size = recorded.map(|known| self.proof.size_hint(known.closure));
            let is_new = tip.update.old.and(self.known(&tip.update.name)).is_none();
            ordered.push(((is_new, place.is_none(), along, written, size), tip));
        }
        ordered.sort_by_key(|(key, _)| *key);
        Ok(ordered.into_iter().map(|(_, tip)| tip).collect())
    }

    /// Read the commits between many new tips at once.
    ///
    /// Each tip builds on the one before it or on a recorded one. Its search for that
    /// passes the commits between them, and would wait for one after the other.
    fn read_history<R: Received>(
        &mut self,
        received: &mut ReceivedGraph<'_, R>,
        tips: &[Tip<'_>],
        limits: GraphLimits,
    ) -> Result<()> {
        let cancel = self.reads.cancel;
        let cancelled = || cancel.is_cancelled();
        let new = tips.iter().map(|tip| tip.new);
        let is_brought = |oid: &ObjectId| self.is_brought(oid);
        let mut open = received.frontier(new, is_brought, limits.max_graph_steps, cancelled)?;
        let mut passed = BTreeSet::<ObjectId>::new();
        // The default branch once pointed at many commits that branches start from.
        let mut may_recall = true;
        loop {
            self.learn_on_line(received, &open, limits)?;
            self.learn_tagged(received, &open, limits)?;
            open.retain(|oid| !passed.contains(oid) && self.recorded(oid).is_none());
            if open.len() < MANY_LINES || passed.len() > PASSED_COMMITS {
                return Ok(());
            }
            if std::mem::take(&mut may_recall) && self.recall(&tips[0].update.name, &open)? {
                continue;
            }
            if passed.is_empty() {
                self.operation.read_packs_ahead();
            }
            passed.extend(&open);
            open = received.earlier_history(open, self, limits, cancelled)?;
        }
    }

    /// Let the tips that follow build on this one.
    pub(super) fn remember(&mut self, tip: &Tip<'_>, described: &Description) -> Result<()> {
        let known = match self.recorded(&tip.new) {
            Some(known) => known,
            None => {
                let base = described.base.map(|known| known.closure);
                let gained = raw(&described.changes.gained)?;
                let lost = raw(&described.changes.lost)?;
                let proof = Arc::make_mut(&mut self.proof);
                let closure = proof.plan(raw_oid(&tip.new)?, base, gained, lost)?;
                Known {
                    tip: tip.new,
                    closure,
                }
            }
        };
        self.pushed.insert(tip.new, known);
        // The next tag descends from the commit of this one, not from this tag. Yet
        // evidence can name only the tag, because no ref points at the commit.
        if let Some(peeled) = &tip.peeled
            && let Some(commit) = peeled.commit
            && !self.pushed.contains_key(&commit)
        {
            self.plan_beneath(known, peeled)?;
            self.pushed.insert(commit, known);
        }
        Ok(())
    }

    /// Know the closure of the commit beneath a tag: what the tag reaches, less all tags.
    fn plan_beneath(&mut self, tag: Known, peeled: &Peeled) -> Result<()> {
        if let Some(commit) = peeled.commit
            && self.recorded(&commit).is_none()
        {
            let mut tags = raw(&peeled.tags)?;
            tags.sort_unstable();
            let proof = Arc::make_mut(&mut self.proof);
            proof.plan(raw_oid(&commit)?, Some(tag.closure), Vec::new(), tags)?;
        }
        Ok(())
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
        // The walk starts at the commit beneath a tag, and of a tag that was deleted only
        // its own closure is known.
        if let Some(known) = self.recorded(&new) {
            return Ok(vec![known]);
        }
        let cancel = self.reads.cancel;
        let cancelled = || cancel.is_cancelled();
        let is_known = |oid: &ObjectId| self.pushed.contains_key(oid) || self.is_brought(oid);
        let mut open = received.frontier([new], is_known, limits.max_graph_steps, cancelled)?;
        let mut found = Vec::from_iter(kept);
        self.drop_reached(&found, &mut open)?;
        if open.is_empty() {
            return Ok(found);
        }
        let mut passed = BTreeSet::new();
        let mut may_recall = true;
        loop {
            self.learn_on_line(received, &open, limits)?;
            self.learn_tagged(received, &open, limits)?;
            found.extend(self.known_among(&open));
            self.drop_reached(&found, &mut open)?;
            if open.is_empty() || passed.len() > PASSED_COMMITS {
                break;
            }
            if may_recall && self.recall(name, &open)? {
                found.extend(self.known_among(&passed));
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

    /// Learn what the commits among `oids` reach that lie on the known line.
    ///
    /// Each closure is the nearest known one with what the commits between them added.
    /// So this learns nothing if no closure on the line is known.
    fn learn_on_line<R: Received>(
        &mut self,
        received: &mut ReceivedGraph<'_, R>,
        oids: &BTreeSet<ObjectId>,
        limits: GraphLimits,
    ) -> Result<()> {
        if oids.iter().all(|oid| self.recorded(oid).is_some()) {
            return Ok(());
        }
        let Some(line) = &mut self.line else {
            return Ok(());
        };
        let history = Arc::clone(&line.history);
        let places = oids.iter().filter_map(|oid| history.place(oid));
        let mut places = places.collect::<BTreeSet<_>>();
        let Some(latest) = places.last().copied() else {
            return Ok(());
        };
        let end = history.end();
        if line.tagged.is_none() {
            let refs = self.base.iter();
            let refs = refs
                .filter_map(|(name, tip)| Some((history.place(tip)?, self.proof.closure(name)?)));
            line.known.extend(refs);
            let newest = self.proof.closure_of(&history.commit(end));
            line.known.extend(newest.map(|closure| (end, closure)));
            let tags = self.refs.entries.iter();
            let tags = tags.filter_map(|tag| history.place(&tag.peeled?));
            line.tagged = Some(tags.collect());
        }
        if places.len() < MANY_LINES {
            let tagged = places.iter().filter_map(|place| line.nearer_tag(*place));
            let tagged = tagged.collect::<BTreeSet<_>>();
            let commits = tagged.iter().map(|place| history.commit(*place));
            let commits = commits.map(ObjectId::Sha1).collect();
            self.learn_tagged(received, &commits, limits)?;
            places.extend(tagged);
        }
        let Some(line) = &mut self.line else {
            return Ok(());
        };
        let recorded = places.iter().filter_map(|place| {
            let closure = self.proof.closure_of(&history.commit(*place))?;
            Some((*place, closure))
        });
        line.known.extend(recorded);
        let is_far = |other: usize| history.distance(latest, other) > FEW_CHANGES;
        if line.known.range(latest..).next().is_none()
            && line.nearest(latest).is_none_or(|(other, _)| is_far(other))
        {
            // The branch has moved on from its newest commit here. Tips that a
            // checkpoint recorded can lead back to it.
            loop {
                let proof = Arc::make_mut(&mut self.proof);
                if !self.reads.wait(proof.recall(history.branch()))? {
                    break;
                }
                if let Some(closure) = proof.closure_of(&history.commit(end)) {
                    line.known.insert(end, closure);
                    break;
                }
            }
        }
        // The newest first, so that each one can build on the one before it.
        for place in places.into_iter().rev() {
            let Some((other, closure)) = line.nearest(place) else {
                return Ok(());
            };
            if other == place {
                continue;
            }
            let (mut added, mut removed) = (history.between(place, other), Vec::new());
            if place < other {
                std::mem::swap(&mut added, &mut removed);
            }
            let proof = Arc::make_mut(&mut self.proof);
            let closure = proof.plan(history.commit(place), Some(closure), added, removed)?;
            line.known.insert(place, closure);
        }
        Ok(())
    }

    /// Learn what the commits among `oids` reach that annotated tags name. Branches
    /// often start at a release, and no ref points at the commit of an annotated tag.
    fn learn_tagged<R: Received>(
        &mut self,
        received: &mut ReceivedGraph<'_, R>,
        oids: &BTreeSet<ObjectId>,
        limits: GraphLimits,
    ) -> Result<()> {
        for oid in oids {
            if self.recorded(oid).is_some() {
                continue;
            }
            let Some(tag) = self.tag_of(oid).and_then(|name| self.known(name)) else {
                continue;
            };
            let cancel = self.reads.cancel;
            let peeled = received.peel(tag.tip, self, limits, || cancel.is_cancelled())?;
            // Only the tag itself proves which commit it names.
            if peeled.commit == Some(*oid) {
                self.plan_beneath(tag, &peeled)?;
            }
        }
        Ok(())
    }

    /// An annotated tag that names `oid`, as the refs tell it.
    fn tag_of(&self, oid: &ObjectId) -> Option<&str> {
        let tagged = self.tagged.get_or_init(|| {
            let refs = self.refs.entries.iter();
            let tags = refs.filter_map(|tag| Some((tag.peeled?, tag.name.as_str())));
            tags.collect()
        });
        tagged.get(oid).copied()
    }

    /// Any tip with a known closure, also of a ref that moved on.
    fn recorded(&self, tip: &ObjectId) -> Option<Known> {
        let closure = self.proof.closure_of(&raw_oid(tip).ok()?)?;
        Some(Known { tip: *tip, closure })
    }

    fn known_among(&self, oids: &BTreeSet<ObjectId>) -> Vec<Known> {
        oids.iter().filter_map(|tip| self.recorded(tip)).collect()
    }

    /// Learn older tips of a ref that reaches some of `oids`, if there are more.
    fn recall(&mut self, name: &str, oids: &BTreeSet<ObjectId>) -> Result<bool> {
        if self.missed_recalls == MISSED_RECALLS {
            return Ok(false);
        }
        let oids = oids.iter().copied().collect::<Vec<_>>();
        let refs = self.likely.iter().copied();
        let refs = [name]
            .into_iter()
            .chain(refs)
            .chain(self.base.keys().map(String::as_str))
            .filter(|name| !self.proof.is_recalled(name));
        let refs = refs.take(ASKED_REFS).map(str::to_owned);
        for name in refs.collect::<Vec<_>>() {
            if self.in_ref(&name, &oids)?.contains(&true) {
                let proof = Arc::make_mut(&mut self.proof);
                if self.reads.wait(proof.recall(&name))? {
                    return Ok(true);
                }
            }
        }
        self.missed_recalls += 1;
        Ok(false)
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
        tip: &Tip<'_>,
        added: Vec<ObjectId>,
        borrow_closures: bool,
        limits: GraphLimits,
    ) -> Result<Described> {
        let name = &tip.update.name;
        let mut bases = Vec::new();
        // A closure from elsewhere ties two refs together, so a small change to what
        // this one had goes without.
        let own = tip.update.old.and(self.known(name));
        self.compare(
            received,
            &mut bases,
            own.map(|own| (own, None)),
            &added,
            limits,
        )?;
        if !is_small(&bases) {
            let neighbour = self.neighbour(name, borrow_closures);
            self.compare(received, &mut bases, neighbour, &added, limits)?;
        }
        if !is_small(&bases) {
            let sibling = self.sibling().map(|sibling| (sibling, None));
            self.compare(received, &mut bases, sibling, &added, limits)?;
        }
        if borrow_closures && !is_small(&bases) {
            let lender = self.lender(name);
            let lender = lender.map(|(name, known)| (known, Some(name)));
            self.compare(received, &mut bases, lender, &added, limits)?;
        }
        let best = bases
            .into_iter()
            .min_by_key(|(_, changes, _)| changes.len());
        let (mut closure, lender) = match best {
            // Another ref can disappear before this evidence is read, so nothing
            // here may depend on it.
            None => {
                let objects = self.everything(&added, limits.max_graph_steps)?;
                (self.since_last_list(tip.new, objects), None)
            }
            Some((base, changes, lender)) => {
                let base = Some(base);
                (Description { base, changes }, lender)
            }
        };
        let edit = tip.edit(&closure);
        // Whatever the evidence builds on, later tips of this push see how near this one
        // is to them if it stays next to its prior.
        if let [prior] = self.priors[..] {
            closure = Description {
                base: Some(prior),
                ..Description::all(added)
            };
        }
        Ok(Described {
            edit,
            lender,
            closure,
        })
    }

    /// Describe all `objects` that `new` reaches by the last such list of this push.
    ///
    /// Nothing tells how the closures of one checkpoint differ, and other ones can lie
    /// too far apart to compare them. Refs share most of their history, so a complete
    /// list for each of many refs would take gigabytes.
    fn since_last_list(&mut self, new: ObjectId, objects: Vec<ObjectId>) -> Description {
        let last = self.listed.replace((new, objects.clone()));
        if let Some((last, held)) = last
            && let Some(base) = self.pushed.get(&last)
        {
            let changes = Changes::between(&held, &objects);
            if changes.len() < objects.len() {
                let base = Some(*base);
                return Description { base, changes };
            }
        }
        Description::all(objects)
    }

    /// Add `base` to the closures that `added` and the priors can be described by,
    /// unless comparing them takes too long.
    fn compare<R: Received>(
        &mut self,
        received: &mut ReceivedGraph<'_, R>,
        bases: &mut Vec<Base>,
        base: Option<(Known, Option<String>)>,
        added: &[ObjectId],
        limits: GraphLimits,
    ) -> Result<()> {
        if let Some((known, lender)) = base
            && let Some(changes) = self.changes(received, known, added, limits)?
        {
            bases.push((known, changes, lender));
        }
        Ok(())
    }

    /// The nearest tip on the known line that evidence for `borrower` can name.
    fn neighbour(&self, borrower: &str, borrow_closures: bool) -> Option<(Known, Option<String>)> {
        let [prior] = self.priors[..] else {
            return None;
        };
        let line = self.line.as_ref()?;
        let around = line.around(line.history.place(&prior.tip)?);
        around.into_iter().find_map(|(place, _)| {
            let commit = ObjectId::Sha1(line.history.commit(place));
            if let Some(known) = self.pushed.get(&commit) {
                return Some((*known, None));
            }
            let name = self.tips.get(&commit).copied();
            let name = name.or_else(|| self.tag_of(&commit))?;
            let may_lend = borrow_closures && name != borrower;
            let known = self.known(name).filter(|_| may_lend)?;
            Some((known, Some(name.to_owned())))
        })
    }

    /// The new tip of another ref in this push that is near to what the priors reach.
    fn sibling(&self) -> Option<Known> {
        let pushed = |prior: &Known| self.pushed.get(&prior.tip).copied();
        if let Some(known) = self.priors.iter().find_map(pushed) {
            return Some(known);
        }
        let prior = self.priors.first()?;
        let mut tips = self.pushed.values();
        let closures = tips.clone().map(|known| known.closure);
        let nearest = self
            .proof
            .nearest(prior.closure, &closures.collect::<Vec<_>>())?;
        tips.find(|known| known.closure == nearest).copied()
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
                let (name, _) = self.proof.nearest_ref(prior.closure, &self.likely)?;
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
            let mut held = self.in_closure(base, added)?.into_iter();
            gained.retain(|_| held.next() == Some(false));
            for prior in priors.iter().filter(|prior| prior.tip != base.tip) {
                let Some(objects) = self.beyond(received, *prior, &[base], limits)? else {
                    return Ok(None);
                };
                gained.extend(objects);
            }
            gained.sort_unstable();
            gained.dedup();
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
        if let [other] = others
            && let Some(line) = &self.line
            && let Some(place) = line.history.place(&known.tip)
            && let Some(from) = line.history.place(&other.tip)
        {
            if place <= from {
                return Ok(Some(Vec::new()));
            }
            // The line lists exactly what each commit added, so no closure has to be asked.
            let is_near = line.history.distance(from, place) as u64 <= COMPARED_OBJECTS;
            let objects = is_near.then(|| line.history.between(from, place));
            return Ok(objects.map(|objects| objects.into_iter().map(ObjectId::Sha1).collect()));
        }
        let mut recorded = None;
        for other in others {
            let proof = &self.proof;
            let missing = proof.missing(known.closure, other.closure, COMPARED_OBJECTS);
            recorded = self.reads.wait(missing)?;
            if recorded.is_some() {
                break;
            }
        }
        if let [other] = others
            && recorded.is_none()
            && self
                .proof
                .nearest(known.closure, &[other.closure])
                .is_some()
        {
            // The recorded changes between them are more than a comparison may take.
            return Ok(None);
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
        let cancel = self.reads.cancel;
        let priors = std::mem::replace(&mut self.priors, others.to_vec());
        let objects = receive_plan::beyond_priors(received, known.tip, self, limits, || {
            cancel.is_cancelled()
        });
        self.priors = priors;
        Ok(objects?)
    }

    /// List `added` and all that the priors reach, sorted.
    pub(super) fn everything(&self, added: &[ObjectId], maximum: usize) -> Result<Vec<ObjectId>> {
        let priors = self.priors.iter().map(|prior| prior.closure);
        let priors = priors.collect::<Vec<_>>();
        let held = self.reads.wait(self.proof.objects_in(&priors))?;
        if held.len() > maximum {
            return Err(Error::Request(
                "Visibility base exceeds the graph object limit",
            ));
        }
        let mut objects = added.to_vec();
        objects.extend(held.into_iter().map(ObjectId::Sha1));
        objects.sort_unstable();
        objects.dedup();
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
