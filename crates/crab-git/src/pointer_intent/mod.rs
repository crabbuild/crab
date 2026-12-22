//! Committed Git attributes selecting managed native pointer representations.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;

use bstr::ByteSlice;
use gix_hash::ObjectId;
use gix_object::Kind;

use crate::{incoming_pack::BaseObject, receive_plan::GraphLimits};

mod literal;
pub use literal::{LiteralAdmissionError, admit_literals, verify_literal_overlap};

type SourceError = Box<dyn std::error::Error + Send + Sync>;

/// Failure inspecting immutable source history for native filter intent.
#[derive(Debug, thiserror::Error)]
pub enum IntentError {
    #[error("native pointer intent object {oid} could not be read")]
    Source {
        oid: ObjectId,
        #[source]
        source: SourceError,
    },
    #[error("native pointer intent object {0} is missing")]
    Missing(ObjectId),
    #[error("native pointer intent object {0} has the wrong kind")]
    Kind(ObjectId),
    #[error("native pointer intent object {oid} is invalid")]
    Decode {
        oid: ObjectId,
        #[source]
        source: gix_object::decode::Error,
    },
    #[error("committed attributes path cannot be represented on this platform")]
    Path(#[from] bstr::Utf8Error),
    #[error("native pointer intent exceeds its {0} limit")]
    Limit(&'static str),
    #[error("native pointer intent inspection cancelled")]
    Cancelled,
}

/// Compute the collision-checked Git identity of exact candidate bytes.
pub fn blob_id(bytes: &[u8]) -> Result<ObjectId, gix_hash::hasher::Error> {
    crate::incoming_pack::GeneratedObject::new(Kind::Blob, bytes.to_vec())
        .map(|object| object.oid())
}

/// Find candidate blob IDs selected by `filter=crab` anywhere in source history.
///
/// The reader must return identity-verified, structurally valid objects. Only
/// committed root/nested attributes participate; local index, worktree, global
/// and info attributes are not authority for imported Git bytes. One managed
/// occurrence makes the OID managed across the repository, preventing literal
/// evidence from masking a missing native payload at another path.
/// `admitted` authenticates object kind and complete immutable history against
/// the same destination capture, never physical presence. The caller validates
/// incoming graph kinds first. Admitted commits need no repeat traversal; trees
/// may be pruned only when every candidate is absent from that visibility.
pub fn managed_blobs(
    roots: &[ObjectId],
    candidates: &BTreeSet<ObjectId>,
    limits: GraphLimits,
    read: &mut dyn FnMut(&ObjectId) -> Result<Option<BaseObject>, SourceError>,
    admitted: &mut dyn FnMut(&ObjectId, Kind) -> Result<bool, SourceError>,
    cancelled: impl Fn() -> bool,
) -> Result<BTreeSet<ObjectId>, IntentError> {
    if candidates.is_empty() {
        return Ok(BTreeSet::new());
    }
    let mut visible_candidate = false;
    for oid in candidates {
        visible_candidate |= admitted(oid, Kind::Blob)
            .map_err(|source| IntentError::Source { oid: *oid, source })?;
    }
    let mut walk = Walk {
        limits,
        read,
        admitted,
        prune_trees: !visible_candidate,
        cancelled,
        steps: 0,
        bytes: 0,
    };
    let mut pending = roots.iter().map(|oid| (*oid, None)).collect::<Vec<_>>();
    let mut seen = HashSet::new();
    let mut trees = HashSet::new();
    let mut managed = BTreeSet::new();
    while let Some((oid, kind)) = pending.pop() {
        walk.step()?;
        if !seen.insert(oid) {
            continue;
        }
        if let Some(kind) = kind
            && walk.admitted(oid, kind)?
        {
            continue;
        }
        let object = walk.object(oid, kind)?;
        if object.kind == Kind::Commit && walk.admitted(oid, Kind::Commit)? {
            continue;
        }
        match object.kind {
            Kind::Commit => {
                let commit = gix_object::CommitRef::from_bytes(&object.data, gix_hash::Kind::Sha1)
                    .map_err(|source| IntentError::Decode { oid, source })?;
                pending.extend(commit.parents().map(|oid| (oid, Some(Kind::Commit))));
                walk.tree(commit.tree(), candidates, &mut trees, &mut managed)?;
            }
            Kind::Tag => {
                let tag = gix_object::TagRef::from_bytes(&object.data, gix_hash::Kind::Sha1)
                    .map_err(|source| IntentError::Decode { oid, source })?;
                pending.push((tag.target(), Some(tag.target_kind)));
            }
            Kind::Tree => walk.tree(oid, candidates, &mut trees, &mut managed)?,
            Kind::Blob => {}
        }
    }
    Ok(managed)
}

/// Collect native-pointer-shaped blobs at occurrences the given commits introduce.
///
/// `commits` must hold every commit a pushed pack's revision walk includes:
/// those reachable from its tips but not from its excluded tips, which must be
/// visible history. Visible history already satisfies literal intent: evidence
/// is never admitted for visible content, and pushes reject literals at managed
/// paths. An occurrence equal to its first parent's (same path, entry and
/// committed attributes) adds nothing, so that pack carries only blobs read
/// here. Old blobs that move or gain new attributes are read like new ones.
/// `read` must verify object identities.
pub fn introduced_pointer_blobs(
    commits: &[ObjectId],
    limits: GraphLimits,
    read: &mut dyn FnMut(&ObjectId) -> Result<Option<BaseObject>, SourceError>,
    cancelled: impl Fn() -> bool,
) -> Result<BTreeMap<ObjectId, u64>, IntentError> {
    visit_introduced_objects(commits, limits, read, &mut |_| {}, cancelled, |_, _| {})
}

/// Report the commits and changed trees and blobs inspected by
/// [`introduced_pointer_blobs`]. Ignore repeated visits by identity.
/// Only a successful complete walk against a visible parent proves coverage.
///
/// `prefetch` names the trees and blobs of one depth before `read` asks for
/// them. It may warm storage or do nothing; only `read` supplies bytes.
pub fn visit_introduced_objects(
    commits: &[ObjectId],
    limits: GraphLimits,
    read: &mut dyn FnMut(&ObjectId) -> Result<Option<BaseObject>, SourceError>,
    prefetch: &mut dyn FnMut(&[ObjectId]),
    cancelled: impl Fn() -> bool,
    mut visit: impl FnMut(ObjectId, &BaseObject),
) -> Result<BTreeMap<ObjectId, u64>, IntentError> {
    let mut never = |_: &ObjectId, _: Kind| -> Result<bool, SourceError> { Ok(false) };
    let mut walk = Walk {
        limits,
        read,
        admitted: &mut never,
        prune_trees: false,
        cancelled,
        steps: 0,
        bytes: 0,
    };
    let mut pointers = BTreeMap::new();
    let mut seen_blobs = HashSet::new();
    let mut seen_trees = HashSet::new();
    let mut trees = Vec::with_capacity(commits.len());
    for commit in commits {
        let object = walk.object(*commit, Some(Kind::Commit))?;
        visit(*commit, &object);
        let (tree, parent) = commit_roots(*commit, &object)?;
        let previous = match parent {
            Some(parent) => {
                Some(commit_roots(parent, &walk.object(parent, Some(Kind::Commit))?)?.0)
            }
            None => None,
        };
        trees.push((tree, previous));
    }
    let mut blobs = Vec::new();
    // Walk whole depths across all commits. Each depth is known before its
    // first read, so cold storage costs one wait per depth, not one per object.
    loop {
        // Changed attributes clear `previous`: an equal tree is unchanged.
        trees.retain(|&(tree, previous)| {
            previous != Some(tree) && seen_trees.insert((tree, previous))
        });
        if trees.is_empty() && blobs.is_empty() {
            return Ok(pointers);
        }
        let depth = trees
            .iter()
            .flat_map(|&(tree, previous)| std::iter::once(tree).chain(previous))
            .chain(blobs.iter().copied())
            .collect::<Vec<_>>();
        prefetch(&depth);
        for oid in blobs.drain(..) {
            let blob = walk.object(oid, Some(Kind::Blob))?;
            visit(oid, &blob);
            if matches!(crate::classify(&blob.data), crate::PointerKind::Crab(_)) {
                pointers.insert(oid, blob.data.len() as u64);
            }
        }
        for (tree, previous) in std::mem::take(&mut trees) {
            let current = walk.object(tree, Some(Kind::Tree))?;
            visit(tree, &current);
            let current = entries(tree, &current.data)?;
            let prior = match previous {
                Some(oid) => Some((oid, walk.object(oid, Some(Kind::Tree))?)),
                None => None,
            };
            let prior = match &prior {
                Some((oid, object)) => entries(*oid, &object.data)?,
                None => Vec::new(),
            };
            let prior = prior
                .into_iter()
                .map(|entry| (entry.filename, entry))
                .collect::<HashMap<_, _>>();
            let attributes = b".gitattributes".as_bstr();
            let identity =
                |entry: &gix_object::tree::EntryRef<'_>| (entry.mode, entry.oid.to_owned());
            // A changed attributes file can reclassify every path below it.
            let changed = current
                .iter()
                .find(|entry| entry.filename == attributes)
                .map(identity)
                != prior.get(attributes).map(identity);
            for entry in current {
                walk.step()?;
                let before = prior.get(entry.filename).filter(|_| !changed);
                if before.is_some_and(|before| identity(before) == identity(&entry)) {
                    continue;
                }
                let oid = entry.oid.to_owned();
                if entry.mode.is_tree() {
                    let before = before
                        .filter(|before| before.mode.is_tree())
                        .map(|before| before.oid.to_owned());
                    trees.push((oid, before));
                } else if !entry.mode.is_commit() && seen_blobs.insert(oid) {
                    blobs.push(oid);
                }
            }
        }
    }
}

fn commit_roots(
    oid: ObjectId,
    object: &BaseObject,
) -> Result<(ObjectId, Option<ObjectId>), IntentError> {
    let commit = gix_object::CommitRef::from_bytes(&object.data, gix_hash::Kind::Sha1)
        .map_err(|source| IntentError::Decode { oid, source })?;
    Ok((commit.tree(), commit.parents().next()))
}

fn entries(oid: ObjectId, data: &[u8]) -> Result<Vec<gix_object::tree::EntryRef<'_>>, IntentError> {
    gix_object::TreeRefIter::from_bytes(data, gix_hash::Kind::Sha1)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|source| IntentError::Decode { oid, source })
}

struct Walk<'a, C> {
    limits: GraphLimits,
    read: &'a mut dyn FnMut(&ObjectId) -> Result<Option<BaseObject>, SourceError>,
    cancelled: C,
    admitted: &'a mut dyn FnMut(&ObjectId, Kind) -> Result<bool, SourceError>,
    prune_trees: bool,
    steps: usize,
    bytes: u64,
}

enum Work {
    Tree(ObjectId, Vec<u8>),
    Blob(ObjectId, Vec<u8>),
    Leave {
        context: blake3::Hash,
        attributes_bytes: usize,
    },
}

type TreeContexts = HashSet<(ObjectId, blake3::Hash, blake3::Hash)>;

impl<C: Fn() -> bool> Walk<'_, C> {
    fn admitted(&mut self, oid: ObjectId, kind: Kind) -> Result<bool, IntentError> {
        if !matches!(kind, Kind::Commit | Kind::Tree) || (kind == Kind::Tree && !self.prune_trees) {
            return Ok(false);
        }
        (self.admitted)(&oid, kind).map_err(|source| IntentError::Source { oid, source })
    }

    fn step(&mut self) -> Result<(), IntentError> {
        if (self.cancelled)() {
            return Err(IntentError::Cancelled);
        }
        self.steps = self
            .steps
            .checked_add(1)
            .filter(|n| *n <= self.limits.max_graph_steps)
            .ok_or(IntentError::Limit("graph steps"))?;
        Ok(())
    }

    fn object(&mut self, oid: ObjectId, kind: Option<Kind>) -> Result<BaseObject, IntentError> {
        self.step()?;
        let object = (self.read)(&oid)
            .map_err(|source| IntentError::Source { oid, source })?
            .ok_or(IntentError::Missing(oid))?;
        if kind.is_some_and(|kind| object.kind != kind) {
            return Err(IntentError::Kind(oid));
        }
        if object.data.len() > self.limits.max_object_bytes {
            return Err(IntentError::Limit("object bytes"));
        }
        self.bytes = self
            .bytes
            .checked_add(object.data.len() as u64)
            .filter(|n| *n <= self.limits.max_read_bytes)
            .ok_or(IntentError::Limit("read bytes"))?;
        Ok(object)
    }

    fn tree(
        &mut self,
        root: ObjectId,
        candidates: &BTreeSet<ObjectId>,
        seen: &mut TreeContexts,
        managed: &mut BTreeSet<ObjectId>,
    ) -> Result<(), IntentError> {
        let mut search = gix_attributes::Search::default();
        let mut metadata = gix_attributes::search::MetadataCollection::default();
        let mut context = blake3::hash(b"committed-git-attributes");
        let mut pending = vec![Work::Tree(root, Vec::new())];
        let mut retained = 0usize;
        while let Some(work) = pending.pop() {
            self.step()?;
            match work {
                Work::Leave {
                    context: parent,
                    attributes_bytes,
                } => {
                    search.pop_pattern_list();
                    retained -= attributes_bytes;
                    context = parent;
                }
                Work::Blob(oid, path) => {
                    retained -= path.len();
                    let mut out = gix_attributes::search::Outcome::default();
                    out.initialize_with_selection(&metadata, ["filter"]);
                    search.pattern_matching_relative_path(
                        path.as_bstr(),
                        gix_glob::pattern::Case::Sensitive,
                        Some(false),
                        &mut out,
                    );
                    if out
                        .iter_selected()
                        .any(|found| found.assignment.state.as_bstr() == Some(b"crab".as_bstr()))
                    {
                        managed.insert(oid);
                    }
                }
                Work::Tree(oid, path) => {
                    retained -= path.len();
                    if self.admitted(oid, Kind::Tree)? {
                        continue;
                    }
                    if !seen.insert((oid, blake3::hash(&path), context)) {
                        continue;
                    }
                    let object = self.object(oid, Some(Kind::Tree))?;
                    let entries =
                        gix_object::TreeRefIter::from_bytes(&object.data, gix_hash::Kind::Sha1)
                            .collect::<Result<Vec<_>, _>>()
                            .map_err(|source| IntentError::Decode { oid, source })?;
                    if let Some(entry) = entries.iter().find(|entry| {
                        entry.filename == b".gitattributes".as_bstr()
                            && matches!(entry.mode.value(), 0o100644 | 0o100755)
                    }) {
                        let attributes = self.object(entry.oid.to_owned(), Some(Kind::Blob))?;
                        let mut source = path.clone();
                        source.extend_from_slice(b".gitattributes");
                        search.add_patterns_buffer(
                            &attributes.data,
                            source.as_bstr().to_path()?.to_owned(),
                            Some(Path::new("")),
                            &mut metadata,
                            path.is_empty(),
                        );
                        let parent = context;
                        let mut hash = blake3::Hasher::new();
                        hash.update(context.as_bytes());
                        hash.update(entry.oid.as_bytes());
                        context = hash.finalize();
                        retained = retained
                            .checked_add(attributes.data.len())
                            .ok_or(IntentError::Limit("retained bytes"))?;
                        pending.push(Work::Leave {
                            context: parent,
                            attributes_bytes: attributes.data.len(),
                        });
                    }
                    for entry in entries.into_iter().rev() {
                        let oid = entry.oid.to_owned();
                        let tree = entry.mode.is_tree();
                        if !tree
                            && (!matches!(entry.mode.value(), 0o100644 | 0o100755)
                                || !candidates.contains(&oid))
                        {
                            continue;
                        }
                        let mut child = path.clone();
                        child.extend_from_slice(entry.filename.as_bytes());
                        if tree {
                            child.push(b'/');
                        }
                        retained = retained
                            .checked_add(child.len())
                            .ok_or(IntentError::Limit("retained bytes"))?;
                        pending.push(if tree {
                            Work::Tree(oid, child)
                        } else {
                            Work::Blob(oid, child)
                        });
                        self.step()?;
                    }
                    if retained > self.limits.max_object_bytes {
                        return Err(IntentError::Limit("retained bytes"));
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
