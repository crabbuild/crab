//! Exact Git ref planning and bounded incoming graph validation.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    sync::Arc,
};

use bstr::ByteSlice;
use gix_hash::ObjectId;
use gix_object::Kind;

use crate::{
    incoming_pack::{BaseObject, IncomingPack, IncomingPackError},
    object_check::Node,
    pointer_detect::PointerKind,
};

type Result<T> = std::result::Result<T, ReceivePlanError>;
type SourceError = Box<dyn std::error::Error + Send + Sync>;

mod changed_paths;
mod graph;
mod received;
mod visibility;
use graph::{Cover, Validator, is_history, parents, same_kind};
pub use {
    graph::{Peeled, ReceivedGraph},
    received::{Received, ReceivedEntry, ReceivedObject, VerifiedObjects},
    visibility::{
        CommitObserver, HistoryStep, RefVisibility, VisibilitySource, beyond_priors, history_steps,
        plan_visibility, plan_visibility_with_commits,
    },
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
/// `trusted_kinds` may return a kind only when a committed visibility proof covers
/// that object's complete Git closure. Mere presence in a pack or locator is not
/// sufficient. Return `None` when no such proof exists; validation then reads and
/// traverses the object. Every method must bound allocations and I/O deadlines.
pub trait GraphSource {
    /// Answer for each object, in order.
    fn trusted_kinds(
        &mut self,
        oids: &[ObjectId],
    ) -> std::result::Result<Vec<Option<Kind>>, SourceError>;

    /// Tell which objects any closure may hold, in order. In doubt, it may.
    ///
    /// Validation asks this about received trees and blobs. It checks their links
    /// itself, so it needs no proof of them.
    fn may_hold(&mut self, oids: &[ObjectId]) -> std::result::Result<Vec<bool>, SourceError> {
        Ok(vec![true; oids.len()])
    }

    /// Tell for which received objects there is a proof, in order.
    ///
    /// Like [`Self::trusted_kinds`], but the receiver knows their kinds already.
    fn holds(&mut self, oids: &[ObjectId]) -> std::result::Result<Vec<bool>, SourceError> {
        let kinds = self.trusted_kinds(oids)?;
        Ok(kinds.iter().map(Option::is_some).collect())
    }

    fn read(&mut self, oid: &ObjectId) -> std::result::Result<Option<BaseObject>, SourceError>;

    /// Read an object that a proven object links to, so its proof is known.
    fn read_proven(
        &mut self,
        oid: &ObjectId,
    ) -> std::result::Result<Option<BaseObject>, SourceError> {
        self.read(oid)
    }

    /// Read the first few of `oids`, which proven objects link to, in order.
    ///
    /// Returns at least one. A distant source should read many of them at once.
    fn read_proven_together(
        &mut self,
        oids: &[ObjectId],
    ) -> std::result::Result<Vec<Option<BaseObject>>, SourceError> {
        let first = oids.iter().take(1);
        first.map(|oid| self.read_proven(oid)).collect()
    }

    /// Whether the committed commit or tag `from` reaches `to`, if a proven closure tells.
    ///
    /// `None` makes validation read the history of `from`.
    fn reaches(
        &mut self,
        _from: &ObjectId,
        _to: &ObjectId,
    ) -> std::result::Result<Option<bool>, SourceError> {
        Ok(None)
    }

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
    crate::object_check::inspect(kind, data)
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

/// Validates an atomic ref batch without rewriting objects or publishing any data.
///
/// The caller must recheck the same base refs under its writer locks before
/// publication, prove every returned pointer dependency, and bind the result to
/// the same pinned generation. Quarantine integrity alone is insufficient.
/// Object sources execute synchronously; run this operation on a blocking worker.
pub fn validate<R: Received, S: GraphSource, C: Fn() -> bool>(
    graph: &mut ReceivedGraph<'_, R>,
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
    let mut validator = Validator::new(graph, source, limits, cancelled);
    validator.check_received()?;
    // A push can create a thousand branches at old commits.
    validator.ask_unreceived(updates.iter().filter_map(|update| update.new))?;
    let mut roots = Vec::new();
    let mut peeled = BTreeMap::new();
    let mut tag_commits = BTreeMap::new();
    let mut linear_history = BTreeMap::new();
    let mut rewritten_refs = BTreeSet::new();
    let mut keeps_watched_directory = false;
    let mut commits = BTreeSet::new();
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
        let kind = validator.kind(new)?;
        let is_branch = update.name.starts_with("refs/heads/");
        roots.push((new, if is_branch { Kind::Commit } else { kind }));
        let mut current = new;
        let mut seen = HashSet::new();
        while validator.kind(current)? == Kind::Tag {
            validator.step()?;
            if !seen.insert(current) {
                return Err(ReceivePlanError::Invalid {
                    oid: current,
                    reason: "tag cycle",
                });
            }
            current = validator.target(current)?;
        }
        let kind = validator.kind(current)?;
        if kind == Kind::Commit && update.name.starts_with("refs/tags/") {
            tag_commits.insert(update.name.clone(), current);
        }
        if current != new {
            peeled.insert(update.name.clone(), current);
        }
        if kind == Kind::Commit {
            commits.insert(current);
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
    let mut inspected_trees = HashSet::new();
    if validator.source.subtree().is_some() {
        for tree in validator.root_trees(commits)? {
            validator.inspect_subtree(None, tree, &mut inspected_trees)?;
        }
    }
    let mut creation_bases = BTreeMap::new();
    let changed_path_hashes = validator.changed_path_hashes(
        updates,
        &rewritten_refs,
        &mut inspected_trees,
        &mut creation_bases,
    )?;
    // Comparing trees shows which of their entries a checked tree already holds.
    validator.connected(roots)?;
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

#[cfg(test)]
mod tests;
