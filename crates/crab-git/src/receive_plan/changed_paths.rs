use std::cmp::Ordering;

use super::*;

#[derive(Clone)]
struct PathHash {
    hasher: blake3::Hasher,
    empty: bool,
}

impl PathHash {
    fn root() -> Self {
        Self {
            hasher: blake3::Hasher::new(),
            empty: true,
        }
    }

    fn child(&self, name: &[u8]) -> Self {
        let mut child = self.clone();
        if !child.empty {
            child.hasher.update(b"/");
        }
        child.hasher.update(name);
        child.empty = false;
        child
    }

    fn finish(self) -> [u8; 32] {
        self.hasher.finalize().into()
    }
}

/// The earlier version of a compared directory.
#[derive(Clone, Copy)]
struct Earlier {
    tree: ObjectId,
    /// The object that links to `tree`, if `connected` checks that object.
    parent: Option<ObjectId>,
    proven: bool,
}

/// Two versions of one directory. An absent version is an empty one.
struct Pair {
    old: Option<Earlier>,
    new: Option<ObjectId>,
    path: PathHash,
}

impl<R: Received, S: GraphSource, C: Fn() -> bool> Validator<'_, '_, R, S, C> {
    pub(super) fn changed_path_hashes(
        &mut self,
        updates: &[RefUpdate],
        rewritten_refs: &BTreeSet<String>,
        inspected_trees: &mut HashSet<ObjectId>,
        creation_bases: &mut BTreeMap<String, BranchBase>,
    ) -> Result<BTreeSet<[u8; 32]>> {
        let mut paths = BTreeSet::new();
        let mut tips = Vec::new();
        for update in updates {
            let Some(mut oid) = update.new else { continue };
            if let Some(old) = update.old
                && update.name.starts_with("refs/heads/")
                && rewritten_refs.contains(&update.name)
            {
                // A rewrite can remove a locked path while introducing no
                // commits, such as when the new tip is an existing ancestor.
                let old = Earlier {
                    proven: self.trusted_kind(old)?.is_some(),
                    tree: self.commit_tree(old)?,
                    // No received object needs to lead to the old tip.
                    parent: None,
                };
                let new = self.commit_tree(oid)?;
                self.compare_trees(Some(old), new, &mut paths)?;
            }
            let inspect_tip = self.source.inspect_visible_tip(&oid);
            if !inspect_tip && self.trusted_kind(oid)?.is_some() {
                continue;
            }
            loop {
                match self.kind(oid)? {
                    Kind::Tag => oid = self.target(oid)?,
                    Kind::Commit => {
                        tips.push((oid, inspect_tip));
                        break;
                    }
                    Kind::Tree | Kind::Blob => break,
                }
                if self.trusted_kind(oid)?.is_some() {
                    break;
                }
            }
        }

        // A final-tree comparison misses a changed path reverted by a later commit
        // in the same push. Inspect every commit until committed visibility begins.
        // Parents come first. Remember a boundary only along a single-parent
        // chain, since a merge has no unique introduction to compare with.
        let mut bases = HashMap::new();
        let commits = self.new_commits(tips)?;
        let objects = self.graph.incoming.objects();
        let trees = objects.filter(|(_, object)| object.kind == Kind::Tree);
        self.graph.covers.reserve(trees.count());
        for oid in commits {
            let commit = self.commit(oid)?;
            let tree = self.commit_tree(oid)?;
            let inspected = parents(&commit).find(|parent| bases.contains_key(parent));
            let inspected = inspected
                .map(|parent| self.commit_tree(parent))
                .transpose()?;
            self.inspect_subtree(inspected, tree, inspected_trees)?;
            let mut links = parents(&commit);
            let base = match (links.next(), links.next()) {
                (None, _) => Some(BranchBase::Empty),
                (Some(parent), None) => bases
                    .get(&parent)
                    .copied()
                    .unwrap_or(Some(BranchBase::Commit(parent))),
                _ => None,
            };
            bases.insert(oid, base);
            if parents(&commit).next().is_none() {
                self.compare_trees(None, tree, &mut paths)?;
            }
            for parent in parents(&commit) {
                let old = Earlier {
                    proven: self.trusted_kind(parent)?.is_some(),
                    tree: self.commit_tree(parent)?,
                    parent: Some(parent),
                };
                self.compare_trees(Some(old), tree, &mut paths)?;
            }
        }
        for update in updates {
            if update.old.is_none()
                && update.name.starts_with("refs/heads/")
                && let Some(base) = update
                    .new
                    .and_then(|oid| bases.get(&oid))
                    .copied()
                    .flatten()
            {
                creation_bases.insert(update.name.clone(), base);
            }
        }
        Ok(paths)
    }

    /// Commits that `tips` reach before committed visibility begins, parents first.
    ///
    /// `true` marks a tip to include even though it is visible.
    fn new_commits(&mut self, tips: Vec<(ObjectId, bool)>) -> Result<Vec<ObjectId>> {
        enum Visit {
            Enter { oid: ObjectId, visible: bool },
            Leave(ObjectId),
        }

        let mut pending = tips
            .into_iter()
            .map(|(oid, visible)| Visit::Enter { oid, visible })
            .collect::<Vec<_>>();
        let mut seen = HashSet::new();
        let mut commits = Vec::new();
        while let Some(visit) = pending.pop() {
            let (oid, visible) = match visit {
                Visit::Enter { oid, visible } => (oid, visible),
                Visit::Leave(oid) => {
                    commits.push(oid);
                    continue;
                }
            };
            self.step()?;
            if (!visible && self.trusted_kind(oid)?.is_some()) || !seen.insert(oid) {
                continue;
            }
            let commit = self.commit(oid)?;
            pending.push(Visit::Leave(oid));
            pending.extend(parents(&commit).map(|oid| Visit::Enter {
                oid,
                visible: false,
            }));
        }
        Ok(commits)
    }

    pub(super) fn commit_tree(&mut self, oid: ObjectId) -> Result<ObjectId> {
        self.commit(oid)?;
        self.target(oid)
    }

    /// The trees of `commits`, each loaded.
    ///
    /// A push can create a thousand branches at old commits, so this reads together
    /// what the source has.
    pub(super) fn root_trees(&mut self, commits: BTreeSet<ObjectId>) -> Result<Vec<ObjectId>> {
        let is_proven = |oid: &&ObjectId| self.proven_kind(oid).is_some();
        let proven = commits.iter().filter(is_proven).copied();
        let proven = proven.collect::<Vec<_>>();
        self.read_together(&proven)?;
        let trees = proven.into_iter().map(|commit| self.commit_tree(commit));
        let trees = trees.collect::<Result<Vec<_>>>()?;
        self.read_together(&trees)?;
        for tree in trees {
            // A proven commit proves its tree as well.
            self.load_linked(tree, true)?;
        }
        let trees = commits.into_iter().map(|commit| self.commit_tree(commit));
        trees.collect()
    }

    fn tree(&mut self, oid: ObjectId, proven: bool) -> Result<Arc<Node>> {
        let node = self.load_linked(oid, proven || self.proven_kind(&oid).is_some())?;
        same_kind(oid, Kind::Tree, node.kind)?;
        Ok(node)
    }

    // Both commits usually share a tree near the root, so this reads little
    // that the inspection of the changed paths does not read as well.
    pub(super) fn same_entry(
        &mut self,
        old: ObjectId,
        new: ObjectId,
        path: &[&[u8]],
    ) -> Result<bool> {
        let mut old = self.commit_tree(old)?;
        let mut new = self.commit_tree(new)?;
        for name in path {
            if old == new {
                return Ok(true);
            }
            let left = self.tree(old, false)?;
            let before = left.entries().find(|entry| entry.name == *name);
            let right = self.tree(new, false)?;
            let after = right.entries().find(|entry| entry.name == *name);
            match (before, after) {
                (None, None) => return Ok(true),
                (Some(before), Some(after)) if before.mode == after.mode => {
                    if !before.is_tree() {
                        return Ok(before.oid == after.oid);
                    }
                    (old, new) = (before.oid, after.oid);
                }
                _ => return Ok(false),
            }
        }
        Ok(old == new)
    }

    /// Pass a subtree of `tree` to its observer, unless `seen` has it.
    ///
    /// `inspected` went through here before.
    pub(super) fn inspect_subtree(
        &mut self,
        inspected: Option<ObjectId>,
        tree: ObjectId,
        seen: &mut HashSet<ObjectId>,
    ) -> Result<()> {
        let Some(observer) = self.source.subtree() else {
            return Ok(());
        };
        let root = observer.root;
        let maximum = observer.max_file_bytes;
        let visit_directory = observer.visit_directory;
        let incoming = self.graph.incoming;
        // An entry that both have led to nothing new the first time.
        let changed = inspected.and_then(|old| incoming.difference(&old, &tree));
        let tree = match changed {
            Some((_, changed)) => changed.0,
            None => self.load(tree)?,
        };
        let Some(root_entry) = tree.entries().find(|entry| entry.name == root) else {
            return Ok(());
        };
        let invalid = |oid| ReceivePlanError::Invalid {
            oid,
            reason: "reserved subtree must contain regular blobs",
        };
        if !root_entry.is_tree() {
            return Err(invalid(root_entry.oid));
        }
        if !seen.insert(root_entry.oid) {
            return Ok(());
        }
        let mut pending = vec![(root_entry.oid, root.to_vec())];
        while let Some((tree, prefix)) = pending.pop() {
            self.step()?;
            let tree = self.tree(tree, false)?;
            let files: Vec<_> = tree
                .entries()
                .filter(|entry| !entry.is_tree())
                .map(|entry| entry.name)
                .collect();
            visit_directory(&files).map_err(|source| ReceivePlanError::Subtree { source })?;
            for entry in tree.entries() {
                self.step()?;
                let mut path = prefix.clone();
                path.push(b'/');
                path.extend_from_slice(entry.name);
                if entry.is_tree() {
                    pending.push((entry.oid, path));
                    continue;
                }
                let oid = entry.oid;
                let received = self.graph.incoming.get(&oid);
                if entry.mode != 0o100644 || received.is_some_and(|object| object.size > maximum) {
                    return Err(invalid(oid));
                }
                let object = match self.graph.incoming.read(&oid)? {
                    Some(object) => object,
                    None => self
                        .source
                        .read(&oid)
                        .map_err(|source| ReceivePlanError::Source { oid, source })?
                        .ok_or(ReceivePlanError::Invalid {
                            oid,
                            reason: "reserved subtree blob requires content for validation",
                        })?,
                };
                if object.kind != Kind::Blob || object.data.len() > maximum {
                    return Err(invalid(oid));
                }
                let Some(observer) = self.source.subtree() else {
                    return Err(ReceivePlanError::Cancelled);
                };
                (observer.visit)(&path, oid, &object.data)
                    .map_err(|source| ReceivePlanError::Subtree { source })?;
            }
        }
        Ok(())
    }

    /// Hash each path that differs, and note which links only the new trees have.
    fn compare_trees(
        &mut self,
        old: Option<Earlier>,
        new: ObjectId,
        paths: &mut BTreeSet<[u8; 32]>,
    ) -> Result<()> {
        let mut pending = vec![Pair {
            old,
            new: Some(new),
            path: PathHash::root(),
        }];
        while let Some(Pair { old, new, path }) = pending.pop() {
            self.step()?;
            if old.is_some() && old.map(|old| old.tree) == new {
                continue;
            }
            // The entries that both versions have make no difference here.
            let incoming = self.graph.incoming;
            let both = old.zip(new);
            let changed = both.and_then(|(old, new)| incoming.difference(&old.tree, &new));
            let (before, after) = match changed {
                Some((before, after)) => (Some(before.0), Some(after.0)),
                None => (
                    old.map(|old| self.tree(old.tree, old.proven)).transpose()?,
                    new.map(|new| self.tree(new, false)).transpose()?,
                ),
            };
            let mut before = before.iter().flat_map(|tree| tree.entries()).peekable();
            let mut after = after.iter().flat_map(|tree| tree.entries()).peekable();
            let mut links = Vec::new();
            loop {
                let order = match (before.peek(), after.peek()) {
                    (None, None) => break,
                    (Some(_), None) => Ordering::Less,
                    (None, Some(_)) => Ordering::Greater,
                    // Equal names never pair a directory with a file.
                    (Some(old), Some(new)) => old.order(new),
                };
                self.step()?;
                let left = (order != Ordering::Greater)
                    .then(|| before.next())
                    .flatten();
                let right = (order != Ordering::Less).then(|| after.next()).flatten();
                if let (Some(left), Some(right)) = (left, right)
                    && (left.oid, left.mode) == (right.oid, right.mode)
                {
                    continue;
                }
                let Some(entry) = right.or(left) else {
                    continue;
                };
                if let Some(link) = right.and_then(|entry| entry.link())
                    && left.and_then(|entry| entry.link()) != Some(link)
                {
                    links.push(link);
                }
                let path = path.child(entry.name);
                if entry.is_tree() {
                    pending.push(Pair {
                        old: old.zip(left).map(|(old, entry)| Earlier {
                            tree: entry.oid,
                            parent: old.parent.map(|_| old.tree),
                            proven: old.proven,
                        }),
                        new: right.map(|entry| entry.oid),
                        path,
                    });
                } else {
                    paths.insert(path.finish());
                }
            }
            if let (Some(old), Some(new)) = (old, new)
                && let Some(parent) = old.parent
            {
                // Settle `old` first, so that no later comparison makes the
                // check of its links rely on `new` in turn.
                self.graph.covers.entry(old.tree).or_insert(Cover::Nothing);
                self.graph.covers.entry(new).or_insert(Cover::Base {
                    base: old.tree,
                    parent,
                    links,
                });
            }
        }
        Ok(())
    }
}
