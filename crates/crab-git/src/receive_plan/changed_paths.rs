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

impl<R: Received, S: GraphSource, C: Fn() -> bool> Validator<'_, R, S, C> {
    pub(super) fn changed_path_hashes(
        &mut self,
        updates: &[RefUpdate],
        rewritten_refs: &BTreeSet<String>,
        inspected_trees: &mut HashSet<ObjectId>,
        creation_bases: &mut BTreeMap<String, BranchBase>,
    ) -> Result<BTreeSet<[u8; 32]>> {
        let mut paths = BTreeSet::new();
        let mut pending = Vec::new();
        for update in updates {
            let Some(mut oid) = update.new else { continue };
            if let Some(old) = update.old
                && update.name.starts_with("refs/heads/")
                && rewritten_refs.contains(&update.name)
            {
                // A rewrite can remove a locked path while introducing no
                // commits, such as when the new tip is an existing ancestor.
                let old_tree = self.commit_tree(old)?;
                let new_tree = self.commit_tree(oid)?;
                self.collect_tree_changes(
                    Some(old_tree),
                    Some(new_tree),
                    PathHash::root(),
                    &mut paths,
                )?;
            }
            let inspect_tip = self.source.inspect_visible_tip(&oid);
            if !inspect_tip && self.trusted_kind(oid)?.is_some() {
                continue;
            }
            loop {
                let node = self.load(oid)?;
                if node.kind != Kind::Tag {
                    if node.kind == Kind::Commit {
                        pending.push((oid, inspect_tip));
                    }
                    break;
                }
                oid = node
                    .links
                    .first()
                    .ok_or(ReceivePlanError::Invalid {
                        oid,
                        reason: "tag has no target",
                    })?
                    .0;
                if self.trusted_kind(oid)?.is_some() {
                    break;
                }
            }
        }

        let mut commits = HashSet::new();
        // A final-tree comparison misses a changed path reverted by a later commit
        // in the same push. Inspect every commit until committed visibility begins.
        while let Some((oid, inspect_tip)) = pending.pop() {
            self.step()?;
            if (!inspect_tip && self.trusted_kind(oid)?.is_some()) || !commits.insert(oid) {
                continue;
            }
            let node = self.load(oid)?;
            if node.kind != Kind::Commit {
                return Err(ReceivePlanError::Kind {
                    oid,
                    expected: Kind::Commit,
                    actual: node.kind,
                });
            }
            let tree = node
                .links
                .first()
                .ok_or(ReceivePlanError::Invalid {
                    oid,
                    reason: "commit has no tree",
                })?
                .0;
            self.inspect_subtree(tree, inspected_trees)?;
            let parents = node
                .links
                .iter()
                .filter_map(|(oid, kind)| (*kind == Kind::Commit).then_some(*oid))
                .collect::<Vec<_>>();
            if parents.is_empty() {
                self.collect_tree_changes(None, Some(tree), PathHash::root(), &mut paths)?;
            } else {
                for parent in &parents {
                    let parent_tree = self.commit_tree(*parent)?;
                    self.collect_tree_changes(
                        Some(parent_tree),
                        Some(tree),
                        PathHash::root(),
                        &mut paths,
                    )?;
                }
            }
            pending.extend(parents.into_iter().map(|parent| (parent, false)));
        }
        // Use only the verified graph visited above. An incoming pack may
        // include old objects, unrelated refs and unreachable commits.
        let mut bases = HashMap::new();
        for update in updates {
            if update.old.is_some() || !update.name.starts_with("refs/heads/") {
                continue;
            }
            let Some(mut tip) = update.new.filter(|oid| commits.contains(oid)) else {
                continue;
            };
            let mut chain = Vec::new();
            let base = loop {
                if let Some(base) = bases.get(&tip) {
                    break *base;
                }
                if !commits.contains(&tip) {
                    break Some(BranchBase::Commit(tip));
                }
                self.step()?;
                let Some(node) = self.nodes.get(&tip) else {
                    break None;
                };
                chain.push(tip);
                let mut parents = node.links.iter().filter(|(_, kind)| *kind == Kind::Commit);
                let Some((parent, _)) = parents.next() else {
                    break Some(BranchBase::Empty);
                };
                // A merge can have several boundaries. Never choose its first
                // parent as proof of the entire introduction.
                if parents.next().is_some() {
                    break None;
                }
                tip = *parent;
            };
            for oid in chain {
                bases.insert(oid, base);
            }
            if let Some(base) = base {
                creation_bases.insert(update.name.clone(), base);
            }
        }
        Ok(paths)
    }

    pub(super) fn commit_tree(&mut self, oid: ObjectId) -> Result<ObjectId> {
        let node = self.load(oid)?;
        if node.kind != Kind::Commit {
            return Err(ReceivePlanError::Kind {
                oid,
                expected: Kind::Commit,
                actual: node.kind,
            });
        }
        node.links
            .first()
            .map(|(tree, _)| *tree)
            .ok_or(ReceivePlanError::Invalid {
                oid,
                reason: "commit has no tree",
            })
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
            let before = self.tree_entries(Some(old))?.remove(*name);
            let after = self.tree_entries(Some(new))?.remove(*name);
            match (before, after) {
                (None, None) => return Ok(true),
                (Some(before), Some(after)) if before.mode == after.mode => {
                    if !is_tree(&before) {
                        return Ok(before.oid == after.oid);
                    }
                    (old, new) = (before.oid, after.oid);
                }
                _ => return Ok(false),
            }
        }
        Ok(old == new)
    }

    pub(super) fn inspect_subtree(
        &mut self,
        tree: ObjectId,
        seen: &mut HashSet<ObjectId>,
    ) -> Result<()> {
        let Some(observer) = self.source.subtree() else {
            return Ok(());
        };
        let root = observer.root;
        let maximum = observer.max_file_bytes;
        let visit_directory = observer.visit_directory;
        let Some(root_entry) = self
            .load(tree)?
            .tree
            .into_iter()
            .find(|entry| entry.name == root)
        else {
            return Ok(());
        };
        let invalid = |oid| ReceivePlanError::Invalid {
            oid,
            reason: "reserved subtree must contain regular blobs",
        };
        if !is_tree(&root_entry) {
            return Err(invalid(root_entry.oid));
        }
        if !seen.insert(root_entry.oid) {
            return Ok(());
        }
        let mut pending = vec![(root_entry.oid, root.to_vec())];
        while let Some((tree, prefix)) = pending.pop() {
            self.step()?;
            let entries = self.tree_entries(Some(tree))?;
            let files: Vec<_> = entries
                .values()
                .filter(|entry| !is_tree(entry))
                .map(|entry| entry.name.as_slice())
                .collect();
            visit_directory(&files).map_err(|source| ReceivePlanError::Subtree { source })?;
            for entry in entries.into_values() {
                self.step()?;
                let mut path = prefix.clone();
                path.push(b'/');
                path.extend_from_slice(&entry.name);
                if is_tree(&entry) {
                    pending.push((entry.oid, path));
                    continue;
                }
                let oid = entry.oid;
                if entry.mode != 0o100644
                    || self.incoming.size(&oid).is_some_and(|size| size > maximum)
                {
                    return Err(invalid(oid));
                }
                let object = match self.incoming.load(&oid)?.map(ReceivedObject::into_inner) {
                    Some(received::Inner::Bytes(object)) => object,
                    Some(received::Inner::Verified { .. }) | None => self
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

    fn collect_tree_changes(
        &mut self,
        old: Option<ObjectId>,
        new: Option<ObjectId>,
        prefix: PathHash,
        paths: &mut BTreeSet<[u8; 32]>,
    ) -> Result<()> {
        let mut pending = vec![(old, new, prefix)];
        while let Some((old, new, prefix)) = pending.pop() {
            self.step()?;
            if old.is_some() && old == new {
                continue;
            }
            let old_entries = self.tree_entries(old)?;
            let new_entries = self.tree_entries(new)?;
            let names = old_entries
                .keys()
                .chain(new_entries.keys())
                .cloned()
                .collect::<BTreeSet<_>>();
            for name in names {
                self.step()?;
                let old = old_entries.get(&name);
                let new = new_entries.get(&name);
                let path = prefix.child(&name);
                match (old, new) {
                    (Some(old), Some(new)) if old.mode == new.mode && old.oid == new.oid => {}
                    (Some(old), Some(new)) if is_tree(old) && is_tree(new) => {
                        pending.push((Some(old.oid), Some(new.oid), path));
                    }
                    (Some(old), Some(new)) => {
                        self.collect_entry(old, path.clone(), paths, &mut pending, true);
                        self.collect_entry(new, path, paths, &mut pending, false);
                    }
                    (Some(old), None) => {
                        self.collect_entry(old, path, paths, &mut pending, true);
                    }
                    (None, Some(new)) => {
                        self.collect_entry(new, path, paths, &mut pending, false);
                    }
                    (None, None) => {}
                }
            }
        }
        Ok(())
    }

    fn tree_entries(&mut self, oid: Option<ObjectId>) -> Result<BTreeMap<Vec<u8>, TreeEntry>> {
        let Some(oid) = oid else {
            return Ok(BTreeMap::new());
        };
        let node = self.load(oid)?;
        if node.kind != Kind::Tree {
            return Err(ReceivePlanError::Kind {
                oid,
                expected: Kind::Tree,
                actual: node.kind,
            });
        }
        Ok(node
            .tree
            .into_iter()
            .map(|entry| (entry.name.clone(), entry))
            .collect())
    }

    fn collect_entry(
        &self,
        entry: &TreeEntry,
        path: PathHash,
        paths: &mut BTreeSet<[u8; 32]>,
        pending: &mut Vec<(Option<ObjectId>, Option<ObjectId>, PathHash)>,
        old: bool,
    ) {
        if is_tree(entry) {
            let pair = if old {
                (Some(entry.oid), None, path)
            } else {
                (None, Some(entry.oid), path)
            };
            pending.push(pair);
        } else {
            paths.insert(path.finish());
        }
    }
}

fn is_tree(entry: &TreeEntry) -> bool {
    entry.mode == 0o040000
}
