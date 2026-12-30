//! What each commit of a branch added, for branches and tags at older commits.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use crab_git::receive_plan::{
    self, GraphLimits, ReceivePlanError, Received, ReceivedGraph, RefUpdate,
};
use crab_metadata::{
    capsule_protocol::Closure,
    git_visibility::{GitVisibilityIndex, GitVisibilityOid, GitVisibilityStep},
};
use gix_hash::ObjectId;

use super::{Result, Source, raw, raw_oid};

/// Objects that a history lists at most. Each takes 20 bytes of memory, and about 24
/// in every checkpoint of the repository.
const MAX_OBJECTS: usize = 256 * 1024;

/// Fewest commits between two that a checkpoint records.
///
/// Where only the checkpoint knows them, a new branch from a commit between two of
/// them costs a walk down to the older one. A branch without more commits than this is
/// walked quickly in any case.
const LEAST_STEP: usize = 32;

/// How many times its own length a longer step lies away from the newest commit.
///
/// People start branches at recent commits more often than at old ones.
const STEP_DISTANCE: usize = 64;

/// What each commit of a branch added, for a branch that one push brought as a whole.
///
/// A push is described by its difference from tips whose complete closure is known.
/// The one that fills a repository leaves few such tips. A branch or tag at an older
/// commit would then have to list its whole history. This tells the difference between
/// any two commits of the branch, without a read.
///
/// It stays true whatever happens to the branch, because commits never change. Pass it
/// to later preparations as [`super::Options::history`].
#[derive(Debug)]
pub struct BranchHistory {
    branch: String,
    /// First parents, from the oldest to the newest.
    commits: Vec<GitVisibilityOid>,
    /// Where each commit stands in `commits`, in ascending order of the commits.
    places: Vec<usize>,
    /// What each commit reaches and the one before it does not, commit after commit.
    /// Nothing for the oldest, which can stand for a long history of its own.
    objects: Vec<GitVisibilityOid>,
    /// Where the objects of each commit end.
    ends: Vec<usize>,
}

impl BranchHistory {
    /// Split the history of a branch that the push brings from its root on: the default
    /// one, or else the longest.
    ///
    /// Also lists all that this branch reaches, in ascending order. Returns nothing if
    /// no branch is long enough, or if `source` has a history that is as good.
    pub(super) fn plan<R: Received>(
        received: &mut ReceivedGraph<'_, R>,
        updates: &[RefUpdate],
        source: &mut Source<'_>,
        limits: GraphLimits,
    ) -> Result<Option<(Arc<Self>, Vec<ObjectId>)>> {
        let cancel = source.reads.cancel;
        let cancelled = || cancel.is_cancelled();
        let refs = source.refs;
        let default = refs.head.as_ref().map(|head| head.name.as_str());
        let default = default.or(refs.unborn_head.as_deref());
        let rank = |branch: &str, commits: usize| (Some(branch) == default, commits);
        let branches = updates.iter().filter_map(|update| {
            let is_branch = update.name.starts_with("refs/heads/");
            Some((update.name.as_str(), update.new.filter(|_| is_branch)?))
        });
        let branches = branches.collect::<Vec<_>>();
        let lengths = received.lines(branches.iter().map(|(_, tip)| *tip), cancelled)?;
        let best = branches
            .into_iter()
            .zip(lengths)
            .filter(|(_, commits)| *commits > LEAST_STEP)
            .max_by_key(|((branch, _), commits)| rank(branch, *commits));
        let Some(((branch, tip), commits)) = best else {
            return Ok(None);
        };
        if let Some(line) = &source.line {
            let known = &line.history;
            let (known_rank, newest) = (rank(&known.branch, known.commits.len()), known.newest());
            // A branch that was rewritten has left its old line.
            if known_rank >= rank(branch, commits) && source.visible(&[newest])? == [true] {
                return Ok(None);
            }
        }
        let earlier = received.frontier([tip], |_| false, limits.max_graph_steps, cancelled);
        let steps = earlier.and_then(|earlier| {
            if earlier.is_empty() {
                receive_plan::history_steps(received, tip, source, limits, MAX_OBJECTS, cancelled)
            } else {
                // The walk would read from storage what the repository has.
                Ok(Vec::new())
            }
        });
        let steps = match steps {
            // The push itself needs none of them.
            Err(ReceivePlanError::Limit(_)) => Vec::new(),
            steps => steps?,
        };
        if steps.len() <= LEAST_STEP {
            return Ok(None);
        }
        let mut history = Self {
            branch: branch.to_owned(),
            commits: Vec::with_capacity(steps.len()),
            places: (0..steps.len()).collect(),
            objects: Vec::new(),
            ends: Vec::with_capacity(steps.len()),
        };
        let mut closure = Vec::new();
        for step in steps {
            if !history.commits.is_empty() {
                history.objects.extend(raw(&step.added)?);
            }
            history.commits.push(raw_oid(&step.commit)?);
            history.ends.push(history.objects.len());
            closure.extend(step.added);
        }
        let commits = &history.commits;
        history.places.sort_unstable_by_key(|place| commits[*place]);
        closure.sort_unstable();
        Ok(Some((Arc::new(history), closure)))
    }

    /// How many bytes of memory this takes.
    #[must_use]
    pub fn size(&self) -> usize {
        size_of_val(&*self.commits)
            + size_of_val(&*self.places)
            + size_of_val(&*self.objects)
            + size_of_val(&*self.ends)
    }

    pub(super) fn branch(&self) -> &str {
        &self.branch
    }

    /// The place of the newest commit.
    pub(super) fn end(&self) -> usize {
        self.commits.len() - 1
    }

    pub(super) fn newest(&self) -> ObjectId {
        ObjectId::Sha1(self.commit(self.end()))
    }

    /// Where `commit` stands in this history, counted from the oldest one.
    pub(super) fn place(&self, commit: &ObjectId) -> Option<usize> {
        let compare = |place: &usize| self.commits[*place].as_slice().cmp(commit.as_bytes());
        let found = self.places.binary_search_by(compare).ok()?;
        Some(self.places[found])
    }

    pub(super) fn commit(&self, place: usize) -> GitVisibilityOid {
        self.commits[place]
    }

    /// Count the objects that only one of two commits reaches.
    pub(super) fn distance(&self, left: usize, right: usize) -> usize {
        self.ends[left].abs_diff(self.ends[right])
    }

    /// List these objects in ascending order. They all belong to the newer commit.
    pub(super) fn between(&self, left: usize, right: usize) -> Vec<GitVisibilityOid> {
        let (older, newer) = (left.min(right), left.max(right));
        let mut objects = self.objects[self.ends[older]..self.ends[newer]].to_vec();
        objects.sort_unstable();
        objects
    }

    /// The steps that a checkpoint records, from the oldest to the newest.
    fn steps(&self) -> Vec<GitVisibilityStep> {
        let mut steps = Vec::new();
        let (mut to, mut distance) = (self.end(), 0);
        loop {
            distance += LEAST_STEP.max(distance / STEP_DISTANCE);
            let Some(from) = self.end().checked_sub(distance) else {
                steps.reverse();
                return steps;
            };
            steps.push(GitVisibilityStep {
                from: self.commit(from),
                to: self.commit(to),
                added: self.between(from, to),
            });
            to = from;
        }
    }

    /// Record some of the older commits in the evidence of a checkpoint that shows `refs`.
    ///
    /// They only fit while every move of the branch since is recorded too. A branch
    /// that was rewritten has lost its earlier steps anyway.
    pub(crate) fn record(
        &self,
        index: &mut GitVisibilityIndex,
        refs: &BTreeMap<String, String>,
    ) -> bool {
        let tip = refs.get(&self.branch);
        let tip = tip.and_then(|tip| ObjectId::from_hex(tip.as_bytes()).ok());
        let tip = tip.and_then(|tip| raw_oid(&tip).ok());
        tip.is_some_and(|tip| index.record_earlier_steps(&self.branch, &tip, &self.steps()))
    }
}

/// The commits of one history that a push can build on.
pub(super) struct Line {
    pub(super) history: Arc<BranchHistory>,
    /// Whether this push itself brings them.
    pub(super) is_new: bool,
    /// The known closures of its commits, by place.
    pub(super) known: BTreeMap<usize, Closure>,
    /// Where the annotated tags of the current refs lie. Their closures become known
    /// once somebody reads them. Until the first search on the line, `None`.
    pub(super) tagged: Option<BTreeSet<usize>>,
}

impl Line {
    pub(super) fn new(history: Arc<BranchHistory>, is_new: bool) -> Self {
        Self {
            history,
            is_new,
            known: BTreeMap::new(),
            tagged: None,
        }
    }

    /// The known closures next to `place`, and the one there, from the nearest on.
    pub(super) fn around(&self, place: usize) -> Vec<(usize, Closure)> {
        let below = self.known.range(..=place).rev().take(2);
        let above = self.known.range(place + 1..).take(1);
        let around = below.chain(above);
        let mut around = around
            .map(|(place, closure)| (*place, *closure))
            .collect::<Vec<_>>();
        around.sort_by_key(|(other, _)| self.history.distance(place, *other));
        around
    }

    /// The known closure nearest to `place`.
    pub(super) fn nearest(&self, place: usize) -> Option<(usize, Closure)> {
        self.around(place).first().copied()
    }

    /// The annotated tag nearest to `place`, if nothing as near is known.
    pub(super) fn nearer_tag(&self, place: usize) -> Option<usize> {
        let tagged = self.tagged.as_ref()?;
        let above = tagged.range(place..).next();
        let below = tagged.range(..place).next_back();
        let distance = |other: usize| self.history.distance(place, other);
        let tags = above.into_iter().chain(below).copied();
        let tag = tags.min_by_key(|tag| distance(*tag))?;
        let nearest = self.nearest(place);
        let is_nearer = nearest.is_none_or(|(known, _)| distance(tag) < distance(known));
        is_nearer.then_some(tag)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crab_metadata::capsule_protocol::CapturedVisibility;
    use crab_storage::Store;

    /// A branch whose every commit adds only itself.
    fn long_branch(commits: u32) -> BranchHistory {
        let commits = (0..commits).map(|number| {
            let mut commit = [0; 20];
            commit[..4].copy_from_slice(&number.to_be_bytes());
            commit
        });
        let commits = commits.collect::<Vec<_>>();
        BranchHistory {
            branch: "refs/heads/main".to_owned(),
            places: (0..commits.len()).collect(),
            objects: commits[1..].to_vec(),
            ends: (0..commits.len()).collect(),
            commits,
        }
    }

    #[test]
    fn a_checkpoint_records_longer_steps_the_older_they_are() {
        let history = long_branch(3_000);
        let steps = history.steps();
        let mut end = steps[0].from;
        for step in &steps {
            assert_eq!(step.from, end);
            let ends = [step.from, step.to].map(ObjectId::Sha1);
            let places = ends.map(|commit| history.place(&commit).unwrap());
            assert_eq!(step.added, history.commits[places[0] + 1..=places[1]]);
            end = step.to;
        }
        assert_eq!(ObjectId::Sha1(end), history.newest());
        let lengths = steps.iter().map(|step| step.added.len());
        let lengths = lengths.collect::<Vec<_>>();
        let sum = lengths.iter().sum::<usize>();
        let ends = (lengths.first(), lengths.last(), sum);
        assert_eq!(ends, (Some(&45), Some(&32), 2_959));
    }

    #[test]
    fn a_tag_is_read_only_if_nothing_as_near_is_known() {
        let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
        let mut proof = CapturedVisibility::empty(store).unwrap();
        let history = Arc::new(long_branch(100));
        let mut line = Line::new(Arc::clone(&history), false);
        line.tagged = Some([20, 58].into());
        assert_eq!(
            [10, 30, 50].map(|place| line.nearer_tag(place)),
            [Some(20), Some(20), Some(58)]
        );
        let closure = proof.plan(history.commit(52), None, Vec::new(), Vec::new());
        line.known.insert(52, closure.unwrap());
        assert_eq!(
            [30, 50, 58].map(|place| line.nearer_tag(place)),
            [Some(20), None, Some(58)]
        );
    }
}
