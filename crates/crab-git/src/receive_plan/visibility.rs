//! Exact per-ref reachability evidence for canonical visibility publication.

use std::collections::{VecDeque, hash_map::Entry};

use super::*;

/// A pinned object source that knows the complete closures of some committed tips.
///
/// The prior tips and membership answers must come from the same committed,
/// generation-bound proof as `GraphSource`, or from an earlier plan for the same
/// push. A union of unrelated ref closures is not a valid prior closure. Sources
/// must bound their own I/O and allocations.
pub trait VisibilitySource: GraphSource {
    /// Tips that end a walk. None may lie in the closure of another.
    fn prior_tips(&self) -> Vec<ObjectId>;

    /// Whether a prior closure can hold objects without a trusted kind, because an
    /// earlier plan for the same push described it.
    fn priors_hold_received(&self) -> bool {
        false
    }

    /// Whether any prior tip reaches each object, in order.
    fn in_prior_closures(
        &mut self,
        oids: &[ObjectId],
    ) -> std::result::Result<Vec<bool>, SourceError>;
}

/// Exact objects to include in a new ref's visibility evidence.
#[derive(Debug, PartialEq, Eq)]
pub enum RefVisibility {
    /// The new graph contains every prior closure, plus these sorted objects.
    Additive { added: Vec<ObjectId> },
    /// The sorted complete new closure, replacing any previous visibility.
    Replacement { objects: Vec<ObjectId> },
}

/// What `to` reaches and `from`, an older commit of the same branch, does not.
#[derive(Debug, PartialEq, Eq)]
pub struct HistoryStep {
    pub from: ObjectId,
    pub to: ObjectId,
    /// In ascending order.
    pub added: Vec<ObjectId>,
}

/// Observes the verified messages of commits outside the pinned prior closure.
///
/// Commits arrive from the new tip backwards.
pub type CommitObserver<'a> = dyn FnMut(ObjectId, &[u8]) -> Result<()> + Send + 'a;

/// Computes exact ref reachability without a clone or local object database.
///
/// Reuses the prior closures only after finding all of their tips in the new graph.
/// Otherwise it walks the complete new graph and returns replacement evidence,
/// removing old objects that are no longer reachable. Gitlinks are not followed.
/// A trusted object's existence alone cannot stop reachability traversal.
/// Call after `validate`, on a blocking worker, with the same pinned source and
/// caller-provided bounds. This proves visibility, not ref policy or publication.
pub fn plan_visibility<R: Received, S: VisibilitySource, C: Fn() -> bool>(
    graph: &mut ReceivedGraph<'_, R>,
    new: ObjectId,
    source: &mut S,
    limits: GraphLimits,
    cancelled: C,
) -> Result<RefVisibility> {
    plan_visibility_with_commits(graph, new, source, limits, cancelled, None)
}

/// Computes exact ref reachability and optionally observes newly reachable commits.
pub fn plan_visibility_with_commits<R: Received, S: VisibilitySource, C: Fn() -> bool>(
    graph: &mut ReceivedGraph<'_, R>,
    new: ObjectId,
    source: &mut S,
    limits: GraphLimits,
    cancelled: C,
    observe: Option<&mut CommitObserver<'_>>,
) -> Result<RefVisibility> {
    let priors = source.prior_tips();
    let mut validator = Validator::new(graph, source, limits, cancelled);
    validator.step()?;
    let members = validator.in_prior_closures(&priors)?;
    if let Some((prior, _)) = priors.iter().zip(members).find(|(_, member)| !member) {
        return Err(ReceivePlanError::Invalid {
            oid: *prior,
            reason: "prior visibility does not contain its ref tip",
        });
    }
    if !priors.is_empty() {
        let mut reached = Reached::default();
        let content = validator.history(&mut reached, new, &priors, observe)?;
        // Content cannot lead to a commit or tag that the history does not reach.
        let mut leads_on = true;
        for prior in &priors {
            leads_on &= reached.objects.contains_key(prior) || !is_history(validator.kind(*prior)?);
        }
        if leads_on {
            validator.content(&mut reached, content, &priors)?;
        }
        if priors.iter().all(|tip| reached.objects.contains_key(tip)) {
            return Ok(RefVisibility::Additive {
                added: reached.beyond_priors(),
            });
        }
        // Pruned members are safe only when their whole prior closure is still
        // reachable. Forced rewrites must expand them so old visibility cannot leak.
        return validator.complete(new, None);
    }
    validator.complete(new, observe)
}

/// List what the committed `tip` reaches and no prior tip of `source` does, sorted.
///
/// Returns `None` where that takes more than `limits` allow.
pub fn beyond_priors<R: Received, S: VisibilitySource, C: Fn() -> bool>(
    graph: &mut ReceivedGraph<'_, R>,
    tip: ObjectId,
    source: &mut S,
    limits: GraphLimits,
    cancelled: C,
) -> Result<Option<Vec<ObjectId>>> {
    let priors = source.prior_tips();
    let mut validator = Validator::new(graph, source, limits, cancelled);
    let mut reached = Reached::default();
    let walked = validator
        .history(&mut reached, tip, &priors, None)
        .and_then(|content| validator.content(&mut reached, content, &priors));
    match walked {
        Ok(()) => Ok(Some(reached.beyond_priors())),
        Err(ReceivePlanError::Limit(_)) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Splits what `tip` reaches at commits of its first-parent history.
///
/// Each step starts where the one before ends, and the last one ends at `tip`. So
/// they turn the complete closure of `tip` into the closures of all these commits.
/// Newer steps are shorter. The oldest are left out if all of them would list more
/// than `max_objects`.
pub fn history_steps<R: Received, S: VisibilitySource, C: Fn() -> bool>(
    graph: &mut ReceivedGraph<'_, R>,
    tip: ObjectId,
    source: &mut S,
    limits: GraphLimits,
    max_objects: usize,
    cancelled: C,
) -> Result<Vec<HistoryStep>> {
    let mut validator = Validator::new(graph, source, limits, cancelled);
    let mut reached = Reached::default();
    let mut steps = VecDeque::new();
    let mut listed = 0;
    let mut from = None;
    for to in validator.milestones(tip)? {
        // No later commit may add its links before this walk ends. A cover would
        // otherwise rely on a tree that `to` does not reach.
        let content = validator.history(&mut reached, to, &[], None)?;
        validator.content(&mut reached, content, &[])?;
        let added = sorted(std::mem::take(&mut reached.order));
        if let Some(from) = from.replace(to) {
            listed += added.len();
            steps.push_back(HistoryStep { from, to, added });
        }
        while listed > max_objects
            && let Some(step) = steps.pop_front()
        {
            listed -= step.added.len();
        }
    }
    Ok(steps.into())
}

/// Links that a walk looks ahead for objects to read together.
const LOOK_AHEAD: usize = 1024;

/// Fewest first parents that a [`HistoryStep`] covers.
///
/// A new branch from a commit between two steps costs a walk down to the older one.
const LEAST_STEP: usize = 32;

/// How many times its own length a longer step lies away from the tip.
///
/// People start branches at recent commits more often than at old ones.
const STEP_DISTANCE: usize = 64;

fn sorted(mut oids: Vec<ObjectId>) -> Vec<ObjectId> {
    oids.sort_unstable();
    oids
}

/// Objects that one new tip reaches.
#[derive(Default)]
struct Reached {
    objects: HashMap<ObjectId, Kind>,
    /// The same objects as the walk found them.
    order: Vec<ObjectId>,
    /// Members of the prior closures. The walk does not follow their links.
    members: HashSet<ObjectId>,
    /// Trees whose links the closure holds although the walk did not visit them.
    implied: HashSet<ObjectId>,
}

#[derive(Clone, Copy)]
struct Link {
    oid: ObjectId,
    kind: Kind,
    /// A proven object links here, so this object and its kind are proven too.
    proven: bool,
}

impl Reached {
    fn add(&mut self, link: Link, next: &mut Vec<Link>) -> Result<()> {
        match self.objects.entry(link.oid) {
            Entry::Occupied(seen) => same_kind(link.oid, link.kind, *seen.get()),
            Entry::Vacant(object) => {
                object.insert(link.kind);
                self.order.push(link.oid);
                next.push(link);
                Ok(())
            }
        }
    }

    fn holds(&self, oid: &ObjectId) -> bool {
        self.objects.contains_key(oid) || self.implied.contains(oid)
    }

    fn beyond_priors(mut self) -> Vec<ObjectId> {
        self.order.retain(|oid| !self.members.contains(oid));
        sorted(self.order)
    }
}

impl<R: Received, S: VisibilitySource, C: Fn() -> bool> Validator<'_, '_, R, S, C> {
    fn in_prior_closures(&mut self, oids: &[ObjectId]) -> Result<Vec<bool>> {
        let Some(&oid) = oids.first() else {
            return Ok(Vec::new());
        };
        self.source
            .in_prior_closures(oids)
            .map_err(|source| ReceivePlanError::Source { oid, source })
    }

    /// Find all that `new` reaches.
    fn complete(
        &mut self,
        new: ObjectId,
        observe: Option<&mut CommitObserver<'_>>,
    ) -> Result<RefVisibility> {
        let mut reached = Reached::default();
        let content = self.history(&mut reached, new, &[], observe)?;
        self.content(&mut reached, content, &[])?;
        Ok(RefVisibility::Replacement {
            objects: sorted(reached.order),
        })
    }

    /// Commits on the first-parent history of `tip`, from the oldest to `tip` itself.
    fn milestones(&mut self, tip: ObjectId) -> Result<Vec<ObjectId>> {
        let mut milestones = vec![tip];
        let mut commit = tip;
        while self.kind(commit)? == Kind::Tag {
            self.step()?;
            commit = self.target(commit)?;
        }
        if self.kind(commit)? == Kind::Commit {
            let mut distance = 0;
            let mut next = LEAST_STEP;
            loop {
                let node = self.load(commit)?;
                let Some(parent) = parents(&node).next() else {
                    break;
                };
                self.step()?;
                commit = parent;
                distance += 1;
                if distance == next {
                    milestones.push(commit);
                    next += LEAST_STEP.max(distance / STEP_DISTANCE);
                }
            }
        }
        milestones.reverse();
        Ok(milestones)
    }

    /// Find the commits and tags that `new` reaches, and list what else they link to.
    ///
    /// Does not follow what `reached` holds already or a prior tip reaches.
    fn history(
        &mut self,
        reached: &mut Reached,
        new: ObjectId,
        priors: &[ObjectId],
        mut observe: Option<&mut CommitObserver<'_>>,
    ) -> Result<Vec<Link>> {
        let mut history = Vec::new();
        let mut content = Vec::new();
        let link = Link {
            oid: new,
            kind: self.kind(new)?,
            proven: self.proven_kind(&new).is_some(),
        };
        reached.add(link, &mut history)?;
        while !history.is_empty() {
            let links = self.visit(reached, history, priors, observe.as_deref_mut())?;
            let (commits, trees): (Vec<_>, Vec<_>) =
                links.into_iter().partition(|link| is_history(link.kind));
            history = commits;
            content.extend(trees);
        }
        Ok(content)
    }

    /// Find the trees and blobs that `content` leads to.
    fn content(
        &mut self,
        reached: &mut Reached,
        mut content: Vec<Link>,
        priors: &[ObjectId],
    ) -> Result<()> {
        while !content.is_empty() {
            content = self.visit(reached, content, priors, None)?;
        }
        Ok(())
    }

    /// Visit new objects together and return the objects they link to first.
    fn visit(
        &mut self,
        reached: &mut Reached,
        links: Vec<Link>,
        priors: &[ObjectId],
        mut observe: Option<&mut CommitObserver<'_>>,
    ) -> Result<Vec<Link>> {
        let unproven = links.iter().filter(|link| !link.proven);
        self.ask_unreceived(unproven.map(|link| link.oid))?;
        if !priors.is_empty() {
            let asks_all = self.source.priors_hold_received();
            let asked = links
                .iter()
                .filter(|link| asks_all || link.proven || !self.graph.is_ruled_out(&link.oid))
                .map(|link| link.oid)
                .filter(|oid| !priors.contains(oid))
                .collect::<Vec<_>>();
            let members = self.in_prior_closures(&asked)?;
            let members = asked.into_iter().zip(members);
            reached.members.extend(priors);
            reached
                .members
                .extend(members.filter_map(|(oid, member)| member.then_some(oid)));
        }
        let mut next = Vec::new();
        for (position, Link { oid, kind, proven }) in links.iter().copied().enumerate() {
            if position % LOOK_AHEAD == 0 {
                let links = links[position..].iter().take(LOOK_AHEAD);
                self.look_ahead(reached, links, observe.is_some())?;
            }
            self.step()?;
            let actual = if proven { kind } else { self.kind(oid)? };
            same_kind(oid, kind, actual)?;
            // A blob has no links. Commits, trees and tags still need theirs
            // even if another ref's proof already covers them.
            if kind == Kind::Blob || reached.members.contains(&oid) {
                continue;
            }
            let proven = proven || self.proven_kind(&oid).is_some();
            if kind == Kind::Commit
                && let Some(observe) = observe.as_deref_mut()
            {
                self.observe(oid, proven, observe)?;
            }
            let count = match self.graph.covers.get(&oid) {
                // Whatever holds `parent` also holds its link to `base`, and
                // with that every link of `base`.
                Some(Cover::Base {
                    base,
                    parent,
                    links,
                }) if reached.holds(base) || reached.holds(parent) => {
                    reached.implied.insert(*base);
                    for (oid, kind) in links {
                        let link = Link {
                            oid: *oid,
                            kind: *kind,
                            proven,
                        };
                        reached.add(link, &mut next)?;
                    }
                    links.len()
                }
                _ => {
                    let node = self.pass(oid, proven)?;
                    same_kind(oid, kind, node.kind)?;
                    for (oid, kind) in node.links() {
                        reached.add(Link { oid, kind, proven }, &mut next)?;
                    }
                    node.link_count()
                }
            };
            self.steps(count)?;
        }
        Ok(next)
    }

    /// Read what a walk along `links` needs, as far as it is certain already.
    fn look_ahead<'l>(
        &mut self,
        reached: &Reached,
        links: impl Iterator<Item = &'l Link>,
        is_observed: bool,
    ) -> Result<()> {
        let needed = links.filter(|link| {
            // An observer reads each commit once more for its message.
            let is_read = match link.kind {
                Kind::Blob => false,
                Kind::Commit => !is_observed,
                Kind::Tree | Kind::Tag => true,
            };
            let is_proven = link.proven || self.proven_kind(&link.oid).is_some();
            is_read && is_proven && !reached.members.contains(&link.oid)
        });
        let needed = needed.map(|link| link.oid).collect::<Vec<_>>();
        self.read_together(&needed)
    }

    fn observe(
        &mut self,
        oid: ObjectId,
        proven: bool,
        observe: &mut CommitObserver<'_>,
    ) -> Result<()> {
        // Parsed commits keep no message.
        let object = match self.graph.incoming.read(&oid)? {
            Some(object) => object,
            None if self.graph.incoming.get(&oid).is_some() => {
                return Err(ReceivePlanError::Invalid {
                    oid,
                    reason: "verified commits carry no message to observe",
                });
            }
            None => self.read_source(oid, proven)?.1,
        };
        let commit = crate::object_check::inspect(object.kind, &object.data)
            .map_err(|violation| ReceivePlanError::violation(oid, violation))?;
        observe(oid, commit.message.unwrap_or_default())
    }
}
