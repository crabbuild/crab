//! Bounded checks over received objects and the committed objects they link to.

use super::*;

/// Objects that one question about a received pack may name.
const MAX_QUESTION: usize = 1 << 20;

/// What checking one received pack learns, for the planners that follow.
///
/// Pass one value to [`validate`] first and then to the visibility planners. Its
/// answers hold only for the pinned source that gave them.
pub struct ReceivedGraph<'a, R> {
    pub(super) incoming: &'a R,
    /// Objects read from the source, parsed once.
    nodes: HashMap<ObjectId, Arc<Node>>,
    /// Kinds of proven objects. `None` records that the source has no proof.
    trusted: HashMap<ObjectId, Option<Kind>>,
    pub(super) covers: HashMap<ObjectId, Cover>,
}

/// What a tip names.
pub struct Peeled {
    /// Its tags, from the outside in.
    pub tags: Vec<ObjectId>,
    /// The commit beneath them.
    pub commit: Option<ObjectId>,
}

/// Which links of a received tree need a check of their own.
pub(super) enum Cover {
    /// All of them, because another tree relies on this one.
    Nothing,
    /// Only `links`. The tree `base` holds every other link, and what checks
    /// `base` never relies on this tree. `parent` links to `base`.
    Base {
        base: ObjectId,
        parent: ObjectId,
        links: Vec<(ObjectId, Kind)>,
    },
}

impl<'a, R: Received> ReceivedGraph<'a, R> {
    #[must_use]
    pub fn new(incoming: &'a R) -> Self {
        // The lookup that supplied a delta base enforces the same visibility
        // proof as `GraphSource::trusted_kinds`.
        let trusted = incoming
            .objects()
            .filter(|(_, object)| object.base)
            .map(|(oid, object)| (oid, Some(object.kind)))
            .collect();
        Self {
            incoming,
            nodes: HashMap::new(),
            trusted,
            covers: HashMap::new(),
        }
    }

    /// Whether the source already told that it has no proof of `oid`.
    pub(super) fn is_ruled_out(&self, oid: &ObjectId) -> bool {
        matches!(self.trusted.get(oid), Some(None))
    }

    /// Count the trees of the source that are in memory.
    #[cfg(test)]
    pub(super) fn kept_trees(&self) -> usize {
        let nodes = self.nodes.values();
        nodes.filter(|node| node.kind == Kind::Tree).count()
    }

    /// Commits and tags that `new` tips first reach among the committed and `known` ones.
    ///
    /// A tip in this set whose closure is proven is a candidate prior closure for
    /// [`plan_visibility`], which reuses it only after finding that tip in the
    /// new graph. Follows other received commits and tags, in at most `max_steps`.
    pub fn frontier(
        &self,
        new: impl IntoIterator<Item = ObjectId>,
        known: impl Fn(&ObjectId) -> bool,
        max_steps: usize,
        cancelled: impl Fn() -> bool,
    ) -> Result<BTreeSet<ObjectId>> {
        let mut left = max_steps;
        let mut frontier = BTreeSet::new();
        let mut seen = new.into_iter().collect::<HashSet<_>>();
        let mut pending = seen.iter().copied().collect::<Vec<_>>();
        while let Some(oid) = pending.pop() {
            if cancelled() {
                return Err(ReceivePlanError::Cancelled);
            }
            // A client that knows no current ref sends commits that the repository has.
            let is_committed = self.trusted.get(&oid).is_some_and(Option::is_some);
            let object = match is_committed || known(&oid) {
                true => None,
                false => self.incoming.load(&oid)?,
            };
            let Some(object) = object else {
                frontier.insert(oid);
                continue;
            };
            left = left
                .checked_sub(object.0.link_count())
                .ok_or(ReceivePlanError::Limit("graph steps"))?;
            pending.extend(
                object
                    .0
                    .links()
                    .filter(|(oid, kind)| is_history(*kind) && seen.insert(*oid))
                    .map(|(oid, _)| oid),
            );
        }
        Ok(frontier)
    }

    /// Count the commits on the first-parent history of each of `tips`, or none where
    /// it leads back to a commit that was not received.
    pub fn lines(
        &self,
        tips: impl IntoIterator<Item = ObjectId>,
        cancelled: impl Fn() -> bool,
    ) -> Result<Vec<usize>> {
        let mut counts = HashMap::new();
        let mut lines = Vec::new();
        for tip in tips {
            let mut next = Some(tip);
            let mut passed = Vec::new();
            let mut count = loop {
                let Some(oid) = next else { break Some(0) };
                if let Some(count) = counts.get(&oid) {
                    break *count;
                }
                if cancelled() {
                    return Err(ReceivePlanError::Cancelled);
                }
                let Some(commit) = self.incoming.load(&oid)? else {
                    break None;
                };
                next = parents(&commit.0).next();
                passed.push(oid);
            };
            for oid in passed.into_iter().rev() {
                count = count.map(|count| count + 1);
                counts.insert(oid, count);
            }
            lines.push(count.unwrap_or(0));
        }
        Ok(lines)
    }

    /// Find the commit beneath a validated `tip`.
    pub fn peel<S: GraphSource>(
        &mut self,
        tip: ObjectId,
        source: &mut S,
        limits: GraphLimits,
        cancelled: impl Fn() -> bool,
    ) -> Result<Peeled> {
        let mut validator = Validator::new(self, source, limits, cancelled);
        let mut tags = Vec::new();
        let mut oid = tip;
        // Only tags are read, because a blob can be large.
        while validator.kind(oid)? == Kind::Tag {
            tags.push(oid);
            oid = validator.target(oid)?;
        }
        let is_commit = validator.kind(oid)? == Kind::Commit;
        let commit = is_commit.then_some(oid);
        Ok(Peeled { tags, commit })
    }

    /// When a validated commit says that it was written, in seconds.
    ///
    /// Anyone can claim any time, so no more than the cost of a plan may depend on it.
    pub fn written<S: GraphSource>(
        &mut self,
        commit: ObjectId,
        source: &mut S,
        limits: GraphLimits,
        cancelled: impl Fn() -> bool,
    ) -> Result<i64> {
        let mut validator = Validator::new(self, source, limits, cancelled);
        Ok(validator.load(commit)?.written)
    }

    /// Commits and tags that the committed ones in `oids` link to, read together.
    ///
    /// Continue a [`Self::frontier`] with it where no known tip is near.
    pub fn earlier_history<S: GraphSource>(
        &mut self,
        oids: impl IntoIterator<Item = ObjectId>,
        source: &mut S,
        limits: GraphLimits,
        cancelled: impl Fn() -> bool,
    ) -> Result<BTreeSet<ObjectId>> {
        let mut validator = Validator::new(self, source, limits, cancelled);
        // A ref can name a file, which leads nowhere and can be large.
        let may_lead = |oid: &ObjectId| validator.proven_kind(oid).is_none_or(is_history);
        let oids = oids.into_iter().filter(may_lead).collect::<Vec<_>>();
        validator.read_together(&oids)?;
        let mut earlier = BTreeSet::new();
        for oid in oids {
            let node = validator.load_linked(oid, true)?;
            let links = node.links().filter(|(_, kind)| is_history(*kind));
            earlier.extend(links.map(|(oid, _)| oid));
        }
        Ok(earlier)
    }
}

pub(super) struct Validator<'a, 'g, R, S, C> {
    pub(super) graph: &'a mut ReceivedGraph<'g, R>,
    pub(super) source: &'a mut S,
    pub(super) pointers: BTreeMap<ObjectId, (PointerKind, u64)>,
    limits: GraphLimits,
    steps: usize,
    bytes: u64,
    cancelled: C,
}

impl<'a, 'g, R: Received, S: GraphSource, C: Fn() -> bool> Validator<'a, 'g, R, S, C> {
    pub(super) fn new(
        graph: &'a mut ReceivedGraph<'g, R>,
        source: &'a mut S,
        limits: GraphLimits,
        cancelled: C,
    ) -> Self {
        Self {
            graph,
            source,
            limits,
            cancelled,
            pointers: BTreeMap::new(),
            steps: 0,
            bytes: 0,
        }
    }

    pub(super) fn step(&mut self) -> Result<()> {
        self.steps(1)
    }

    pub(super) fn steps(&mut self, count: usize) -> Result<()> {
        let steps = self
            .steps
            .checked_add(count)
            .filter(|steps| *steps <= self.limits.max_graph_steps)
            .ok_or(ReceivePlanError::Limit("graph steps"))?;
        // A cancellation check costs more than most steps, so 64 share one.
        if steps.div_ceil(64) != self.steps.div_ceil(64) {
            self.check_cancelled()?;
        }
        self.steps = steps;
        Ok(())
    }

    fn check_cancelled(&self) -> Result<()> {
        if (self.cancelled)() {
            return Err(ReceivePlanError::Cancelled);
        }
        Ok(())
    }

    fn charge(&mut self, bytes: usize) -> Result<()> {
        if bytes > self.limits.max_object_bytes {
            return Err(ReceivePlanError::Limit("object bytes"));
        }
        self.bytes = self
            .bytes
            .checked_add(bytes as u64)
            .filter(|bytes| *bytes <= self.limits.max_read_bytes)
            .ok_or(ReceivePlanError::Limit("total object bytes"))?;
        Ok(())
    }

    fn note_pointer(&mut self, oid: ObjectId, pointer: &PointerKind, size: usize) {
        if !matches!(pointer, PointerKind::NotAPointer) {
            self.pointers.insert(oid, (pointer.clone(), size as u64));
        }
    }

    /// Learn which objects the repository has proven, in one question.
    pub(super) fn ask(&mut self, oids: impl IntoIterator<Item = ObjectId>) -> Result<()> {
        let mut unknown = oids
            .into_iter()
            .filter(|oid| !self.graph.trusted.contains_key(oid))
            .collect::<Vec<_>>();
        unknown.sort_unstable();
        unknown.dedup();
        let Some(&oid) = unknown.first() else {
            return Ok(());
        };
        let kinds = self
            .source
            .trusted_kinds(&unknown)
            .map_err(|source| ReceivePlanError::Source { oid, source })?;
        self.graph.trusted.extend(unknown.into_iter().zip(kinds));
        Ok(())
    }

    /// [`Self::ask`] about links, which need no proof if they lead to received objects.
    pub(super) fn ask_unreceived(
        &mut self,
        links: impl IntoIterator<Item = ObjectId>,
    ) -> Result<()> {
        let incoming = self.graph.incoming;
        self.ask(links.into_iter().filter(|oid| incoming.get(oid).is_none()))
    }

    pub(super) fn trusted_kind(&mut self, oid: ObjectId) -> Result<Option<Kind>> {
        self.ask([oid])?;
        Ok(self.proven_kind(&oid))
    }

    /// Kind of an object that an earlier question found proven.
    pub(super) fn proven_kind(&self, oid: &ObjectId) -> Option<Kind> {
        self.graph.trusted.get(oid).copied().flatten()
    }

    /// Kind of any object, read from the source only when nothing else tells it.
    pub(super) fn kind(&mut self, oid: ObjectId) -> Result<Kind> {
        if let Some(object) = self.graph.incoming.get(&oid) {
            return Ok(object.kind);
        }
        match self.trusted_kind(oid)? {
            Some(kind) => Ok(kind),
            None => Ok(self.load(oid)?.kind),
        }
    }

    pub(super) fn load(&mut self, oid: ObjectId) -> Result<Arc<Node>> {
        let proven = self.proven_kind(&oid).is_some();
        self.load_linked(oid, proven)
    }

    /// Load an object. `proven` marks one that a proven object links to.
    pub(super) fn load_linked(&mut self, oid: ObjectId, proven: bool) -> Result<Arc<Node>> {
        if let Some(object) = self.graph.incoming.load(&oid)? {
            return Ok(object.0);
        }
        if let Some(node) = self.graph.nodes.get(&oid) {
            return Ok(Arc::clone(node));
        }
        self.read_source(oid, proven).map(|(node, _)| node)
    }

    /// Load an object that a walk visits only once.
    ///
    /// A long history has more trees than memory should hold, so none is kept.
    pub(super) fn pass(&mut self, oid: ObjectId, proven: bool) -> Result<Arc<Node>> {
        let node = self.load_linked(oid, proven)?;
        if node.kind == Kind::Tree {
            self.graph.nodes.remove(&oid);
        }
        Ok(node)
    }

    /// Read, verify and parse one object from the source.
    pub(super) fn read_source(
        &mut self,
        oid: ObjectId,
        proven: bool,
    ) -> Result<(Arc<Node>, BaseObject)> {
        self.step()?;
        let object = if proven {
            self.source.read_proven(&oid)
        } else {
            self.source.read(&oid)
        };
        let object = object.map_err(|source| ReceivePlanError::Source { oid, source })?;
        self.keep(oid, object)
    }

    /// Verify and parse one object that the source returned.
    fn keep(
        &mut self,
        oid: ObjectId,
        object: Option<BaseObject>,
    ) -> Result<(Arc<Node>, BaseObject)> {
        let object = object.ok_or(ReceivePlanError::Missing { oid })?;
        self.charge(object.data.len())?;
        let node = Arc::new(received::parse(oid, &object)?);
        self.steps(node.link_count())?;
        self.note_pointer(oid, &node.pointer, object.data.len());
        self.graph.nodes.insert(oid, Arc::clone(&node));
        Ok((node, object))
    }

    /// Read proven objects that a walk needs next, so that it doesn't wait for each one.
    pub(super) fn read_together(&mut self, oids: &[ObjectId]) -> Result<()> {
        let is_new = |oid: &&ObjectId| {
            !self.graph.nodes.contains_key(*oid) && self.graph.incoming.get(oid).is_none()
        };
        let oids = oids.iter().filter(is_new).copied().collect::<Vec<_>>();
        let mut left = oids.as_slice();
        // The walk reads a single one itself.
        while let [oid, _, ..] = *left {
            self.check_cancelled()?;
            let objects = self.source.read_proven_together(left);
            let objects = objects.map_err(|source| ReceivePlanError::Source { oid, source })?;
            if objects.is_empty() {
                return Err(ReceivePlanError::Missing { oid });
            }
            let count = objects.len().min(left.len());
            for (oid, object) in left.iter().zip(objects) {
                self.step()?;
                self.keep(*oid, object)?;
            }
            left = &left[count..];
        }
        Ok(())
    }

    pub(super) fn commit(&mut self, oid: ObjectId) -> Result<Arc<Node>> {
        let node = self.load(oid)?;
        same_kind(oid, Kind::Commit, node.kind)?;
        Ok(node)
    }

    /// The object that a tag names, or the tree of a commit.
    pub(super) fn target(&mut self, oid: ObjectId) -> Result<ObjectId> {
        let target = self.load(oid)?.links().next();
        target.map(|(oid, _)| oid).ok_or(ReceivePlanError::Invalid {
            oid,
            reason: "object has no target",
        })
    }

    /// Check every received object, and learn which commits and tags the repository
    /// already has.
    ///
    /// Unreachable objects are included. Otherwise a syntactically corrupt
    /// object could be published for a later ref update.
    pub(super) fn check_received(&mut self) -> Result<()> {
        let incoming = self.graph.incoming;
        let mut unknown = Vec::new();
        let mut content = Vec::new();
        for (oid, object) in incoming.objects() {
            self.step()?;
            self.charge(object.size)?;
            let pointer = incoming.check(&oid)?;
            self.note_pointer(oid, &pointer, object.size);
            if is_history(object.kind) {
                unknown.push(oid);
                // Committed parents and trees join the same question.
                let node = self.load(oid)?;
                self.steps(node.link_count())?;
                let links = node.links().map(|(oid, _)| oid);
                unknown.extend(links.filter(|oid| incoming.get(oid).is_none()));
            } else {
                content.push(oid);
            }
            if unknown.len() >= MAX_QUESTION {
                self.ask_part(std::mem::take(&mut unknown))?;
            }
            if content.len() >= MAX_QUESTION {
                self.rule_out(std::mem::take(&mut content))?;
            }
        }
        self.ask(unknown)?;
        self.rule_out(content)?;
        self.prove_known_trees()
    }

    /// Learn which received trees and blobs no committed closure can hold.
    ///
    /// Files return, so a repository can know one that no likely ref holds. To prove
    /// it would take a question to every ref, and nothing here needs that proof.
    fn rule_out(&mut self, oids: Vec<ObjectId>) -> Result<()> {
        let Some(&oid) = oids.first() else {
            return Ok(());
        };
        let may_hold = self.source.may_hold(&oids);
        let may_hold = may_hold.map_err(|source| ReceivePlanError::Source { oid, source })?;
        for (oid, may_hold) in oids.into_iter().zip(may_hold) {
            if !may_hold {
                self.graph.trusted.entry(oid).or_insert(None);
            }
        }
        Ok(())
    }

    /// Learn which received trees the repository has, if it has some of the history too.
    ///
    /// A client that knows no current ref sends all that its branch reaches. Proofs of
    /// these trees take far less time than to read each one again and check its links.
    fn prove_known_trees(&mut self) -> Result<()> {
        let incoming = self.graph.incoming;
        let is_known = |(oid, object): (ObjectId, ReceivedEntry)| {
            is_history(object.kind) && self.proven_kind(&oid).is_some()
        };
        if !incoming.objects().any(is_known) {
            return Ok(());
        }
        let trees = incoming.objects().filter(|(oid, object)| {
            object.kind == Kind::Tree && !self.graph.trusted.contains_key(oid)
        });
        let trees = trees.map(|(oid, _)| oid).collect::<Vec<_>>();
        for trees in trees.chunks(MAX_QUESTION) {
            let oid = trees[0];
            let held = self.source.holds(trees);
            let held = held.map_err(|source| ReceivePlanError::Source { oid, source })?;
            let held = trees.iter().zip(held).filter(|(_, is_held)| *is_held);
            let kinds = held.map(|(oid, _)| (*oid, Some(Kind::Tree)));
            self.graph.trusted.extend(kinds);
        }
        Ok(())
    }

    /// Ask about some of the received objects and their links, and stop if one is missing.
    ///
    /// A small pack can link to very many objects that do not exist. Finding the
    /// first one early bounds the answers that validation keeps.
    fn ask_part(&mut self, oids: Vec<ObjectId>) -> Result<()> {
        self.ask(oids.iter().copied())?;
        let unproven = oids
            .into_iter()
            .find(|oid| self.graph.incoming.get(oid).is_none() && self.proven_kind(oid).is_none());
        if let Some(oid) = unproven {
            self.load(oid)?;
        }
        Ok(())
    }

    /// Require that every link of a received object, and every root, leads to a
    /// received or proven object of the right kind.
    pub(super) fn connected(&mut self, roots: Vec<(ObjectId, Kind)>) -> Result<()> {
        let incoming = self.graph.incoming;
        let mut open = roots;
        for (oid, _) in incoming.objects() {
            if self.proven_kind(&oid).is_some() {
                continue;
            }
            let count = if let Some(Cover::Base { links, .. }) = self.graph.covers.get(&oid) {
                for link in links {
                    self.check_link(*link, &mut open)?;
                }
                links.len()
            } else {
                let node = self.load(oid)?;
                for link in node.links() {
                    self.check_link(link, &mut open)?;
                }
                node.link_count()
            };
            self.steps(1 + count)?;
        }
        // The server's source proves an object or hides it. Another source can
        // read an object without a proof, whose links then need the same check.
        let mut traversed = HashSet::new();
        while !open.is_empty() {
            self.ask_unreceived(open.iter().map(|(oid, _)| *oid))?;
            for link in std::mem::take(&mut open) {
                self.step()?;
                let mut unproven = Vec::new();
                self.check_link(link, &mut unproven)?;
                for (oid, expected) in unproven {
                    let node = self.load(oid)?;
                    same_kind(oid, expected, node.kind)?;
                    if traversed.insert(oid) {
                        open.extend(node.links());
                    }
                }
            }
        }
        Ok(())
    }

    /// Check a link to a received or proven object, or add it to `open`.
    fn check_link(
        &self,
        (oid, expected): (ObjectId, Kind),
        open: &mut Vec<(ObjectId, Kind)>,
    ) -> Result<()> {
        let received = self.graph.incoming.get(&oid).map(|object| object.kind);
        match received.or_else(|| self.proven_kind(&oid)) {
            Some(kind) => same_kind(oid, expected, kind),
            None => {
                open.push((oid, expected));
                Ok(())
            }
        }
    }

    /// Whether the committed object `from` reaches `to`, if the source can tell.
    fn reaches(&mut self, from: ObjectId, to: ObjectId) -> Result<Option<bool>> {
        if self.graph.incoming.get(&from).is_some() {
            return Ok(None);
        }
        self.source
            .reaches(&from, &to)
            .map_err(|source| ReceivePlanError::Source { oid: from, source })
    }

    /// Whether the history of `new`, a commit or a tag, contains `old`.
    pub(super) fn is_ancestor(&mut self, old: ObjectId, new: ObjectId) -> Result<bool> {
        if old == new {
            return Ok(true);
        }
        let mut pending = vec![new];
        let mut seen = HashSet::from([new]);
        let mut committed = 0_usize;
        while let Some(oid) = pending.pop() {
            self.step()?;
            if self.graph.incoming.get(&oid).is_none() {
                committed += 1;
                // An answer can end the walk, but can cost more than many steps.
                if committed.is_power_of_two() {
                    match self.reaches(oid, old)? {
                        Some(true) => return Ok(true),
                        Some(false) => continue,
                        None => {}
                    }
                }
            }
            for (oid, kind) in self.load(oid)?.links() {
                if oid == old {
                    return Ok(true);
                }
                if is_history(kind) && seen.insert(oid) {
                    pending.push(oid);
                }
            }
        }
        Ok(false)
    }

    pub(super) fn is_linear(&mut self, old: Option<ObjectId>, mut tip: ObjectId) -> Result<bool> {
        while Some(tip) != old {
            self.step()?;
            // Every commit beneath one that the old ref reaches was already
            // part of the ref's history.
            if let Some(old) = old
                && self.reaches(old, tip)? == Some(true)
            {
                return Ok(true);
            }
            let node = self.load(tip)?;
            if node.kind != Kind::Commit {
                return Ok(true);
            }
            let mut parents = parents(&node);
            let Some(parent) = parents.next() else {
                return Ok(true);
            };
            if parents.next().is_some() {
                return old.map_or(Ok(false), |old| self.is_ancestor(tip, old));
            }
            tip = parent;
        }
        Ok(true)
    }
}

pub(super) fn parents(commit: &Node) -> impl Iterator<Item = ObjectId> + '_ {
    commit
        .links()
        .filter_map(|(oid, kind)| (kind == Kind::Commit).then_some(oid))
}

/// Whether an object of this kind links to history instead of holding content.
pub(super) fn is_history(kind: Kind) -> bool {
    matches!(kind, Kind::Commit | Kind::Tag)
}

pub(super) fn same_kind(oid: ObjectId, expected: Kind, actual: Kind) -> Result<()> {
    if expected == actual {
        return Ok(());
    }
    Err(ReceivePlanError::Kind {
        oid,
        expected,
        actual,
    })
}
