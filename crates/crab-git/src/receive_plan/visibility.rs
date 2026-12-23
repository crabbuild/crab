//! Exact per-ref reachability evidence for canonical visibility publication.

use std::collections::hash_map::Entry;

use super::*;

/// A pinned object source with an optional complete prior ref closure.
///
/// The prior tip and membership answers must come from the same committed,
/// generation-bound proof as `GraphSource`, so an object without a trusted kind is
/// in no prior closure. A union of unrelated ref closures is not a valid prior
/// closure. Sources must bound their own I/O and allocations.
pub trait VisibilitySource: GraphSource {
    fn prior_tip(&self) -> Option<ObjectId>;

    /// Answer for each object, in order.
    fn in_prior_closure(
        &mut self,
        oids: &[ObjectId],
    ) -> std::result::Result<Vec<bool>, SourceError>;
}

/// Exact objects to include in a new ref's visibility evidence.
#[derive(Debug, PartialEq, Eq)]
pub enum RefVisibility {
    /// The new graph contains the entire prior closure, plus these sorted objects.
    Additive {
        base: ObjectId,
        added: Vec<ObjectId>,
    },
    /// The sorted complete new closure, replacing any previous visibility.
    Replacement { objects: Vec<ObjectId> },
}

/// Observes the verified messages of commits outside the pinned prior closure.
///
/// Commits arrive from the new tip backwards.
pub type CommitObserver<'a> = dyn FnMut(ObjectId, &[u8]) -> Result<()> + Send + 'a;

/// Computes exact ref reachability without a clone or local object database.
///
/// Reuses a prior closure only after finding its actual tip in the new graph.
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
    let prior = source.prior_tip();
    let mut validator = Validator::new(graph, source, limits, cancelled);
    validator.step()?;
    if let Some(prior) = prior
        && validator.in_prior_closure(&[prior])? != [true]
    {
        return Err(ReceivePlanError::Invalid {
            oid: prior,
            reason: "prior visibility does not contain its ref tip",
        });
    }
    let mut reached = validator.reach(new, prior, observe)?;
    if let Some(prior) = prior {
        if reached.objects.contains_key(&prior) {
            let Reached {
                objects, members, ..
            } = reached;
            return Ok(RefVisibility::Additive {
                base: prior,
                added: sorted(objects.into_keys().filter(|oid| !members.contains(oid))),
            });
        }
        // Pruned members are safe only when their whole prior closure is still
        // reachable. Forced rewrites must expand them so old visibility cannot leak.
        reached = validator.reach(new, None, None)?;
    }
    Ok(RefVisibility::Replacement {
        objects: sorted(reached.objects.into_keys()),
    })
}

fn sorted(oids: impl Iterator<Item = ObjectId>) -> Vec<ObjectId> {
    let mut oids = oids.collect::<Vec<_>>();
    oids.sort_unstable();
    oids
}

/// Objects that one new tip reaches.
#[derive(Default)]
struct Reached {
    objects: HashMap<ObjectId, Kind>,
    /// Members of the prior closure. The walk does not follow their links.
    members: HashSet<ObjectId>,
    /// Trees whose links the closure holds although the walk did not visit them.
    implied: HashSet<ObjectId>,
}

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
                next.push(link);
                Ok(())
            }
        }
    }

    fn holds(&self, oid: &ObjectId) -> bool {
        self.objects.contains_key(oid) || self.implied.contains(oid)
    }
}

impl<R: Received, S: VisibilitySource, C: Fn() -> bool> Validator<'_, '_, R, S, C> {
    fn in_prior_closure(&mut self, oids: &[ObjectId]) -> Result<Vec<bool>> {
        let Some(&oid) = oids.first() else {
            return Ok(Vec::new());
        };
        self.source
            .in_prior_closure(oids)
            .map_err(|source| ReceivePlanError::Source { oid, source })
    }

    /// Find what `new` reaches, without following members of the closure of `prior`.
    ///
    /// Stops after the history when that does not lead to `prior`.
    fn reach(
        &mut self,
        new: ObjectId,
        prior: Option<ObjectId>,
        mut observe: Option<&mut CommitObserver<'_>>,
    ) -> Result<Reached> {
        let mut reached = Reached::default();
        let mut history = Vec::new();
        let mut content = Vec::new();
        let link = Link {
            oid: new,
            kind: self.kind(new)?,
            proven: self.proven_kind(&new).is_some(),
        };
        reached.add(link, &mut history)?;
        while !history.is_empty() {
            let links = self.visit(&mut reached, history, prior, observe.as_deref_mut())?;
            let (commits, trees): (Vec<_>, Vec<_>) =
                links.into_iter().partition(|link| is_history(link.kind));
            history = commits;
            content.extend(trees);
        }
        // Content cannot lead to a commit or tag that the history does not reach.
        if let Some(prior) = prior
            && !reached.objects.contains_key(&prior)
            && is_history(self.kind(prior)?)
        {
            return Ok(reached);
        }
        while !content.is_empty() {
            content = self.visit(&mut reached, content, prior, None)?;
        }
        Ok(reached)
    }

    /// Visit new objects together and return the objects they link to first.
    fn visit(
        &mut self,
        reached: &mut Reached,
        links: Vec<Link>,
        prior: Option<ObjectId>,
        mut observe: Option<&mut CommitObserver<'_>>,
    ) -> Result<Vec<Link>> {
        self.ask(
            links
                .iter()
                .filter(|link| !link.proven)
                .map(|link| link.oid),
        )?;
        if let Some(prior) = prior {
            let proven = links
                .iter()
                .filter(|link| link.proven || self.proven_kind(&link.oid).is_some())
                .map(|link| link.oid)
                .filter(|oid| *oid != prior)
                .collect::<Vec<_>>();
            let members = self.in_prior_closure(&proven)?;
            let members = proven.into_iter().zip(members);
            reached.members.insert(prior);
            reached
                .members
                .extend(members.filter_map(|(oid, member)| member.then_some(oid)));
        }
        let mut next = Vec::new();
        for Link { oid, kind, proven } in links {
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
                    let node = self.load_linked(oid, proven)?;
                    same_kind(oid, kind, node.kind)?;
                    for (oid, kind) in node.links() {
                        reached.add(Link { oid, kind, proven }, &mut next)?;
                    }
                    node.entry_count()
                }
            };
            self.steps(count)?;
        }
        Ok(next)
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
        let commit = crate::object_check::inspect(object.kind, &object.data, false)
            .map_err(|violation| ReceivePlanError::violation(oid, violation))?;
        observe(oid, commit.message.unwrap_or_default())
    }
}
