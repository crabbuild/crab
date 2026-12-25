//! Exact Git ref planning and bounded incoming graph validation.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use bstr::ByteSlice;
use gix_hash::ObjectId;
use gix_object::Kind;

use crate::{
    incoming_pack::{BaseObject, IncomingPack, IncomingPackError},
    pointer_detect::PointerKind,
};

mod received;
pub use received::{Received, ReceivedObject, VerifiedObjects};

type Result<T> = std::result::Result<T, ReceivePlanError>;
type SourceError = Box<dyn std::error::Error + Send + Sync>;

mod changed_paths;
mod visibility;
pub use visibility::{
    CommitObserver, RefVisibility, VisibilitySource, plan_visibility, plan_visibility_with_commits,
    received_frontier,
};

/// One exact ref comparison and replacement; `None` represents absence/deletion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefUpdate {
    pub name: String,
    pub old: Option<ObjectId>,
    pub new: Option<ObjectId>,
}

/// Server policy for a ref; native Git sends no separate force-push flag.
#[derive(Clone, Copy)]
pub struct RefPolicy {
    pub allow_delete: bool,
    pub allow_non_fast_forward: bool,
    pub inspect_linear_history: bool,
}

/// Bounds for one validation, including ancestry walks and trusted frontier lookups.
#[derive(Clone, Copy)]
pub struct GraphLimits {
    pub max_ref_updates: usize,
    pub max_graph_steps: usize,
    pub max_object_bytes: usize,
    pub max_read_bytes: u64,
}

/// Generation-pinned, authorized access to the committed repository.
///
/// `trusted_kind` may return a kind only when a committed visibility proof covers
/// that object's complete Git closure. Mere presence in a pack or locator is not
/// sufficient. Return `None` when no such proof exists; validation then reads and
/// traverses the object. Both methods must bound allocations and I/O deadlines.
pub trait GraphSource {
    fn trusted_kind(&mut self, oid: &ObjectId) -> std::result::Result<Option<Kind>, SourceError>;

    fn read(&mut self, oid: &ObjectId) -> std::result::Result<Option<BaseObject>, SourceError>;

    /// Include changes in this visible commit when collecting paths for publication policy.
    fn inspect_visible_tip(&self, _oid: &ObjectId) -> bool {
        false
    }

    /// Optional caller-owned policy for a rooted tree in newly published commits.
    fn subtree(&mut self) -> Option<&mut SubtreeObserver> {
        None
    }

    /// Optional directory to compare before and after the update of one branch.
    fn watched_directory(&self) -> Option<&WatchedDirectory> {
        None
    }
}

/// A directory of one branch, named by its path components from the root.
#[derive(Clone)]
pub struct WatchedDirectory {
    pub reference: String,
    pub path: &'static [&'static [u8]],
}

type VisitSubtreeFile =
    dyn FnMut(&[u8], ObjectId, &[u8]) -> std::result::Result<(), SourceError> + Send;
type VisitSubtreeDirectory = fn(&[&[u8]]) -> std::result::Result<(), SourceError>;

/// Inspects bounded regular files under one root entry before Git publication.
pub struct SubtreeObserver {
    pub root: &'static [u8],
    pub max_file_bytes: usize,
    pub visit_directory: VisitSubtreeDirectory,
    pub visit: Box<VisitSubtreeFile>,
}

/// A recognized pointer whose backing content needs separate publication proof.
#[derive(Debug)]
pub struct PointerDependency {
    pub blob: ObjectId,
    /// Exact size of the verified Git representation.
    pub git_size: u64,
    pub pointer: PointerKind,
}

/// Comparison origin for a newly introduced linear history.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BranchBase {
    /// The history starts at a root commit.
    Empty,
    /// First parent already visible before the publication.
    Commit(ObjectId),
}

/// Candidate refs after exact comparisons and graph checks, without publication.
#[derive(Debug)]
pub struct ValidatedRefUpdates {
    refs: BTreeMap<String, ObjectId>,
    peeled: BTreeMap<String, ObjectId>,
    tag_commits: BTreeMap<String, ObjectId>,
    pointers: Vec<PointerDependency>,
    changed_path_hashes: BTreeSet<[u8; 32]>,
    creation_bases: BTreeMap<String, BranchBase>,
    linear_history: BTreeMap<String, bool>,
    rewritten_refs: BTreeSet<String>,
    keeps_watched_directory: bool,
}

impl ValidatedRefUpdates {
    /// Returns the complete candidate ref map.
    pub fn refs(&self) -> &BTreeMap<String, ObjectId> {
        &self.refs
    }

    /// Returns peeled targets for changed refs whose targets are annotated tags.
    pub fn peeled(&self) -> &BTreeMap<String, ObjectId> {
        &self.peeled
    }

    /// Returns the commit behind a changed lightweight or annotated tag, if any.
    pub fn tag_commit(&self, reference: &str) -> Option<ObjectId> {
        self.tag_commits.get(reference).copied()
    }

    /// Returns pointers in inspected objects, including imported thin-pack bases.
    pub fn pointers(&self) -> &[PointerDependency] {
        &self.pointers
    }

    /// Returns Blake3 identities for exact raw paths changed by newly introduced commits.
    pub fn changed_path_hashes(&self) -> &BTreeSet<[u8; 32]> {
        &self.changed_path_hashes
    }

    /// Return a new branch's proven base, or None for an ambiguous or absent introduction.
    pub fn creation_base(&self, reference: &str) -> Option<BranchBase> {
        self.creation_bases.get(reference).copied()
    }

    /// Reports whether each inspected ref introduces zero merge commits.
    pub fn linear_history(&self) -> &BTreeMap<String, bool> {
        &self.linear_history
    }

    /// Returns existing refs whose new targets do not fast-forward.
    pub fn rewritten_refs(&self) -> &BTreeSet<String> {
        &self.rewritten_refs
    }

    /// Reports whether the watched branch has the same directory after its update.
    ///
    /// Also false if no update was compared, or if one of its trees cannot be read.
    pub fn keeps_watched_directory(&self) -> bool {
        self.keeps_watched_directory
    }

    /// Retains a published tip together with its validated peel, without rereading it.
    ///
    /// Browse indexes need the commit behind an annotated tag even after its deletion.
    pub fn retain_tip(
        &mut self,
        name: &str,
        target: ObjectId,
        peeled: Option<ObjectId>,
    ) -> Result<()> {
        if self.refs.insert(name.to_owned(), target).is_some() {
            return Err(ReceivePlanError::Stale {
                name: name.to_owned(),
            });
        }
        crate::refname::validate_ref_namespace(self.refs.keys().map(String::as_str))?;
        if let Some(peeled) = peeled {
            self.peeled.insert(name.to_owned(), peeled);
        }
        Ok(())
    }
}

/// A rejected plan leaves both the base refs and the quarantine unchanged.
#[derive(Debug, thiserror::Error)]
pub enum ReceivePlanError {
    #[error("native pointer intent rejected")]
    Intent(#[from] crate::pointer_intent::IntentError),
    #[error(transparent)]
    Namespace(#[from] crate::refname::RefNamespaceError),
    #[error("invalid ref update for {name}: {reason}")]
    Ref { name: String, reason: &'static str },
    #[error("invalid Git ref name {name}")]
    RefName {
        name: String,
        #[source]
        source: gix_validate::reference::name::Error,
    },
    #[error("invalid annotated tag name in {oid}")]
    TagName {
        oid: ObjectId,
        #[source]
        source: gix_validate::tag::name::Error,
    },
    #[error("ref {name} has changed since advertisement")]
    Stale { name: String },
    #[error("non-fast-forward update rejected for {name}")]
    NonFastForward { name: String },
    #[error("object {oid} is missing")]
    Missing { oid: ObjectId },
    #[error("object {oid} has kind {actual}, expected {expected}")]
    Kind {
        oid: ObjectId,
        expected: Kind,
        actual: Kind,
    },
    #[error("invalid object {oid}: {reason}")]
    Invalid { oid: ObjectId, reason: &'static str },
    #[error("cannot parse Git object {oid}")]
    Parse {
        oid: ObjectId,
        #[source]
        source: gix_object::decode::Error,
    },
    #[error("invalid tree path in {oid}")]
    Path {
        oid: ObjectId,
        #[source]
        source: gix_validate::path::component::Error,
    },
    #[error("repository object lookup failed for {oid}")]
    Source {
        oid: ObjectId,
        #[source]
        source: SourceError,
    },
    #[error("repository subtree validation failed: {source}")]
    Subtree {
        #[source]
        source: SourceError,
    },
    #[error("incoming object read failed")]
    Incoming(#[from] IncomingPackError),
    #[error("receive validation exceeds {0}")]
    Limit(&'static str),
    #[error("receive validation cancelled")]
    Cancelled,
}

/// Apply the object rules receive and import share to one identity-verified object.
///
/// Every publisher applies these rules before an object becomes visible; Git's
/// own fsck severities differ. Returns a blob's pointer classification and
/// `NotAPointer` for other kinds.
pub fn check_object(oid: ObjectId, kind: Kind, data: &[u8]) -> Result<PointerKind> {
    crate::object_check::inspect(kind, data, false)
        .map(|structure| structure.pointer)
        .map_err(|violation| ReceivePlanError::violation(oid, violation))
}

impl ReceivePlanError {
    fn violation(oid: ObjectId, violation: crate::object_check::Violation) -> Self {
        use crate::object_check::Violation;
        match violation {
            Violation::Parse(source) => Self::Parse { oid, source },
            Violation::Invalid(reason) => Self::Invalid { oid, reason },
            Violation::Path(source) => Self::Path { oid, source },
            Violation::TagName(source) => Self::TagName { oid, source },
        }
    }
}

#[derive(Clone)]
struct Node {
    kind: Kind,
    links: Vec<(ObjectId, Kind)>,
    tree: Vec<TreeEntry>,
}

#[derive(Clone)]
struct TreeEntry {
    name: Vec<u8>,
    oid: ObjectId,
    mode: u16,
}

struct Validator<'a, R, S, C> {
    incoming: &'a R,
    source: &'a mut S,
    nodes: HashMap<ObjectId, Node>,
    trusted: HashMap<ObjectId, Option<Kind>>,
    pointers: BTreeMap<ObjectId, (PointerKind, u64)>,
    limits: GraphLimits,
    steps: usize,
    bytes: u64,
    cancelled: C,
}

/// Validates an atomic ref batch without rewriting objects or publishing any data.
///
/// The caller must recheck the same base refs under its writer locks before
/// publication, prove every returned pointer dependency, and bind the result to
/// the same pinned generation. Quarantine integrity alone is insufficient.
/// Object sources execute synchronously; run this operation on a blocking worker.
pub fn validate<R: Received, S: GraphSource, C: Fn() -> bool>(
    incoming: &R,
    base: &BTreeMap<String, ObjectId>,
    updates: &[RefUpdate],
    policy: impl Fn(&str) -> RefPolicy,
    source: &mut S,
    limits: GraphLimits,
    cancelled: C,
) -> Result<ValidatedRefUpdates> {
    if cancelled() {
        return Err(ReceivePlanError::Cancelled);
    }
    if updates.len() > limits.max_ref_updates {
        return Err(ReceivePlanError::Limit("ref updates"));
    }
    let mut names = BTreeSet::new();
    let mut refs = base.clone();
    for update in updates {
        let reject = |reason| ReceivePlanError::Ref {
            name: update.name.clone(),
            reason,
        };
        if !update.name.starts_with("refs/") {
            return Err(reject("a fully qualified Git ref is required"));
        }
        gix_validate::reference::name(update.name.as_bytes().as_bstr()).map_err(|source| {
            ReceivePlanError::RefName {
                name: update.name.clone(),
                source,
            }
        })?;
        if !names.insert(&update.name) {
            return Err(reject("duplicate destination"));
        }
        if update.old == update.new {
            return Err(reject("update does not change the ref"));
        }
        if update
            .old
            .into_iter()
            .chain(update.new)
            .any(|oid| oid.is_null())
        {
            return Err(reject("use absence instead of a zero object ID"));
        }
        if base.get(&update.name).copied() != update.old {
            return Err(ReceivePlanError::Stale {
                name: update.name.clone(),
            });
        }
        if update.new.is_none() && !policy(&update.name).allow_delete {
            return Err(reject("deletion is prohibited"));
        }
        match update.new {
            Some(oid) => {
                refs.insert(update.name.clone(), oid);
            }
            None => {
                refs.remove(&update.name);
            }
        }
    }
    // Git cannot store a ref and another ref nested beneath its name. Evaluate
    // the final map so an atomic delete-and-create can replace that namespace.
    crate::refname::validate_ref_namespace(refs.keys().map(String::as_str))?;
    let mut validator = Validator::new(incoming, source, limits, cancelled);
    // Validate all received objects, including unreachable objects. Otherwise a
    // syntactically corrupt object could be published for a later ref update.
    for (oid, _) in incoming.objects() {
        validator.load(oid)?;
    }
    let mut roots = incoming
        .objects()
        .map(|(oid, kind)| (oid, Some(kind)))
        .collect::<Vec<_>>();
    for update in updates {
        if let Some(oid) = update.new {
            let required = update
                .name
                .starts_with("refs/heads/")
                .then_some(Kind::Commit);
            roots.push((oid, required));
        }
    }
    validator.connected(roots)?;
    let mut peeled = BTreeMap::new();
    let mut tag_commits = BTreeMap::new();
    let mut linear_history = BTreeMap::new();
    let mut rewritten_refs = BTreeSet::new();
    let mut keeps_watched_directory = false;
    let mut inspected_trees = HashSet::new();
    for update in updates {
        let Some(new) = update.new else { continue };
        let rule = policy(&update.name);
        if let Some(old) = update.old
            && (!update.name.starts_with("refs/heads/") || !validator.is_ancestor(old, new)?)
        {
            if !rule.allow_non_fast_forward {
                return Err(ReceivePlanError::NonFastForward {
                    name: update.name.clone(),
                });
            }
            rewritten_refs.insert(update.name.clone());
        }
        let mut current = new;
        let mut seen = HashSet::new();
        let kind = loop {
            validator.step()?;
            if !seen.insert(current) {
                return Err(ReceivePlanError::Invalid {
                    oid: current,
                    reason: "tag cycle",
                });
            }
            let node = validator.load(current)?;
            if node.kind != Kind::Tag {
                break node.kind;
            }
            current = node
                .links
                .first()
                .ok_or(ReceivePlanError::Invalid {
                    oid: current,
                    reason: "tag has no target",
                })?
                .0;
        };
        if kind == Kind::Commit && update.name.starts_with("refs/tags/") {
            tag_commits.insert(update.name.clone(), current);
        }
        if current != new {
            peeled.insert(update.name.clone(), current);
        }
        if validator.source.subtree().is_some() && kind == Kind::Commit {
            let tree = validator.commit_tree(current)?;
            validator.inspect_subtree(tree, &mut inspected_trees)?;
        }
        if let Some(old) = update.old
            && let Some(watched) = validator.source.watched_directory()
            && watched.reference == update.name
        {
            let path = watched.path;
            // The caller looks itself after an unknown answer. Damage in the
            // old commit must not refuse the update that repairs it.
            keeps_watched_directory = validator.same_entry(old, new, path).unwrap_or(false);
        }
        if rule.inspect_linear_history {
            linear_history.insert(
                update.name.clone(),
                validator.is_linear(update.old, current)?,
            );
        }
    }
    let mut creation_bases = BTreeMap::new();
    let changed_path_hashes = validator.changed_path_hashes(
        updates,
        &rewritten_refs,
        &mut inspected_trees,
        &mut creation_bases,
    )?;
    Ok(ValidatedRefUpdates {
        refs,
        peeled,
        tag_commits,
        pointers: validator
            .pointers
            .into_iter()
            .map(|(blob, (pointer, git_size))| PointerDependency {
                blob,
                git_size,
                pointer,
            })
            .collect(),
        changed_path_hashes,
        creation_bases,
        linear_history,
        rewritten_refs,
        keeps_watched_directory,
    })
}

impl<'a, R: Received, S: GraphSource, C: Fn() -> bool> Validator<'a, R, S, C> {
    fn new(incoming: &'a R, source: &'a mut S, limits: GraphLimits, cancelled: C) -> Self {
        Self {
            incoming,
            source,
            limits,
            cancelled,
            nodes: HashMap::new(),
            trusted: HashMap::new(),
            pointers: BTreeMap::new(),
            steps: 0,
            bytes: 0,
        }
    }

    fn trusted_kind(&mut self, oid: ObjectId) -> Result<Option<Kind>> {
        if let Some(kind) = self.trusted.get(&oid) {
            return Ok(*kind);
        }
        let kind = self
            .source
            .trusted_kind(&oid)
            .map_err(|source| ReceivePlanError::Source { oid, source })?;
        self.trusted.insert(oid, kind);
        Ok(kind)
    }

    fn step(&mut self) -> Result<()> {
        if (self.cancelled)() {
            return Err(ReceivePlanError::Cancelled);
        }
        self.steps = self
            .steps
            .checked_add(1)
            .filter(|steps| *steps <= self.limits.max_graph_steps)
            .ok_or(ReceivePlanError::Limit("graph steps"))?;
        Ok(())
    }

    fn load(&mut self, oid: ObjectId) -> Result<Node> {
        self.load_observing(oid, None)
    }

    fn load_observing(
        &mut self,
        oid: ObjectId,
        observe: Option<&mut CommitObserver<'_>>,
    ) -> Result<Node> {
        if let Some(node) = self.nodes.get(&oid) {
            return Ok(node.clone());
        }
        self.step()?;
        if let Some(size) = self.incoming.size(&oid) {
            if size > self.limits.max_object_bytes {
                return Err(ReceivePlanError::Limit("object bytes"));
            }
            if (size as u64) > self.limits.max_read_bytes.saturating_sub(self.bytes) {
                return Err(ReceivePlanError::Limit("total object bytes"));
            }
        }
        let object = match self.incoming.load(&oid)?.map(ReceivedObject::into_inner) {
            Some(received::Inner::Verified {
                node,
                size,
                pointer,
            }) => {
                // The receiver computed this identity from the bytes it parsed
                // with the same rules; account for the work it stands in for.
                if observe.is_some() && node.kind == Kind::Commit {
                    return Err(ReceivePlanError::Invalid {
                        oid,
                        reason: "verified commits carry no message to observe",
                    });
                }
                for _ in 0..node.tree.len() {
                    self.step()?;
                }
                self.bytes = self
                    .bytes
                    .checked_add(size as u64)
                    .filter(|bytes| *bytes <= self.limits.max_read_bytes)
                    .ok_or(ReceivePlanError::Limit("total object bytes"))?;
                if !matches!(pointer, PointerKind::NotAPointer) {
                    self.pointers.insert(oid, (pointer, size as u64));
                }
                self.nodes.insert(oid, node.clone());
                return Ok(node);
            }
            Some(received::Inner::Bytes(object)) => object,
            None => self
                .source
                .read(&oid)
                .map_err(|source| ReceivePlanError::Source { oid, source })?
                .ok_or(ReceivePlanError::Missing { oid })?,
        };
        if object.data.len() > self.limits.max_object_bytes {
            return Err(ReceivePlanError::Limit("object bytes"));
        }
        self.bytes = self
            .bytes
            .checked_add(object.data.len() as u64)
            .filter(|bytes| *bytes <= self.limits.max_read_bytes)
            .ok_or(ReceivePlanError::Limit("total object bytes"))?;
        if crate::incoming_pack::object_id(object.kind, &object.data) != oid {
            return Err(ReceivePlanError::Invalid {
                oid,
                reason: "object identity mismatch",
            });
        }
        let node = self.parse(oid, object, observe)?;
        self.nodes.insert(oid, node.clone());
        Ok(node)
    }

    fn parse(
        &mut self,
        oid: ObjectId,
        object: BaseObject,
        observe: Option<&mut CommitObserver<'_>>,
    ) -> Result<Node> {
        let structure = crate::object_check::inspect(object.kind, &object.data, true)
            .map_err(|violation| ReceivePlanError::violation(oid, violation))?;
        for _ in 0..structure.entry_count {
            self.step()?;
        }
        if let (Some(message), Some(observe)) = (structure.message, observe) {
            observe(oid, message)?;
        }
        if !matches!(structure.pointer, PointerKind::NotAPointer) {
            self.pointers
                .insert(oid, (structure.pointer, object.data.len() as u64));
        }
        Ok(Node {
            kind: object.kind,
            links: structure.links,
            tree: structure
                .entries
                .into_iter()
                .map(|entry| TreeEntry {
                    name: entry.name.to_vec(),
                    oid: entry.oid,
                    mode: entry.mode,
                })
                .collect(),
        })
    }

    fn connected(&mut self, mut pending: Vec<(ObjectId, Option<Kind>)>) -> Result<()> {
        let mut visited = HashMap::new();
        while let Some((oid, expected)) = pending.pop() {
            self.step()?;
            let (kind, links) = if let Some(kind) = visited.get(&oid) {
                (*kind, None)
            } else {
                let trusted = self.trusted_kind(oid)?;
                match trusted {
                    Some(kind) => (kind, None),
                    None => {
                        let node = self.load(oid)?;
                        (node.kind, Some(node.links))
                    }
                }
            };
            if let Some(expected) = expected
                && expected != kind
            {
                return Err(ReceivePlanError::Kind {
                    oid,
                    expected,
                    actual: kind,
                });
            }
            visited.insert(oid, kind);
            if let Some(links) = links {
                pending.extend(links.into_iter().map(|(oid, kind)| (oid, Some(kind))));
            }
        }
        Ok(())
    }

    fn is_ancestor(&mut self, old: ObjectId, new: ObjectId) -> Result<bool> {
        let mut pending = vec![new];
        let mut seen = HashSet::new();
        while let Some(oid) = pending.pop() {
            self.step()?;
            if oid == old {
                return Ok(true);
            }
            if !seen.insert(oid) {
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
            pending.extend(
                node.links
                    .into_iter()
                    .filter_map(|(oid, kind)| (kind == Kind::Commit).then_some(oid)),
            );
        }
        Ok(false)
    }

    fn is_linear(&mut self, old: Option<ObjectId>, mut tip: ObjectId) -> Result<bool> {
        while Some(tip) != old {
            self.step()?;
            let node = self.load(tip)?;
            if node.kind != Kind::Commit {
                return Ok(true);
            }
            let mut parents = node
                .links
                .into_iter()
                .filter_map(|(oid, kind)| (kind == Kind::Commit).then_some(oid));
            let Some(parent) = parents.next() else {
                return Ok(true);
            };
            if parents.next().is_some() {
                // If the old ref already reaches this merge, every commit
                // beneath it was already part of the ref's history.
                return old.map_or(Ok(false), |old| self.is_ancestor(tip, old));
            }
            tip = parent;
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests;
