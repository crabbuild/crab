//! Plan what a client lacks of what it asks for.
//!
//! The view's exact closures answer most questions, so the work follows the
//! difference and not the number of refs. A response may repeat what the client has.
//! It never omits what the client lacks.

use std::cmp::Reverse;
use std::collections::{BTreeSet, BinaryHeap, HashMap, HashSet};
use std::future::Future;
use std::iter::Peekable;
use std::time::Instant;

use crab_git::repack::{IncludedTag, NativeFetch};
use crab_metadata::capsule_protocol::{CapturedVisibility, Closure};
use crab_remote_git::{
    CompletedClosures, CorruptionStage, Error, OperationContext, OperationKind, RELATED_OBJECTS,
    RemoteGitObject, RemoteGitRepository, RepositoryRefs, Result, VersionPair,
};
use gix_hash::ObjectId;
use gix_object::{CommitRef, Kind, TagRef, TreeRefIter, tree::EntryRef};
use tokio_util::sync::CancellationToken;

use crate::upload_pack::{
    PackPlan, UploadPackFilter, UploadPackRequest, keep_accepted, native_filter, plan_fresh_clone,
};
use crate::{ReadError, Result as ReadResult};

/// Objects per question about closures. Each one keeps its pages in memory.
const QUESTION: usize = 64 * 1024;
/// Refs that are asked first, and haves that are looked up in them from memory.
const LIKELY_REFS: usize = 16;
const RECOLLECTED_HAVES: usize = 256;
/// Checkpoint closures that a question about haves asks at most.
const HAVE_CLOSURES: usize = 64;
/// Recorded changes that the plan for one want keeps in memory.
const RECORDED_OBJECTS: u64 = 256 * 1024;
/// Closures of the client that each candidate object is looked up in.
const HELD_CLOSURES: usize = 16;
/// Objects that one read keeps in memory, unless less of it is free.
const READ_OBJECTS: usize = 256;
/// Commits that a walk may read for each have inside of a recorded change. Every such
/// have saves at least one commit with its content, which costs far more to send.
const SHORTENING_COMMITS: usize = 16;
/// Commits that the walk passes at once, newest first.
const WALK_COMMITS: usize = 32;
/// How often the walk goes on although only commits of the client are left.
const WALK_PAST: usize = 64;
/// Commits that the walk looks up in the client's closures at once, and the most trees
/// and blobs that it looks up without exception. Each of them can take two reads.
const SOUGHT_OBJECTS: usize = 256;
/// Commits, links to parents, and trees to compare that the walk keeps in memory. One
/// that needs more gives up.
const LONGEST_WALK: usize = 16 * 1024;
const WALK_PARENTS: usize = 64 * 1024;
const WALK_TREES: usize = 128 * 1024;
/// Parents that the content of a commit is compared with. A merge of more brings
/// some content that the client has.
const COMPARED_PARENTS: usize = 16;

type Oid = [u8; 20];

/// What one fetch request asks for and has, within the refs that it may see.
///
/// All of its wants are proven to be visible. Unless the client has a shallow
/// boundary, it has the closure of every common have, apart from what a filter by
/// object type left out.
pub struct FetchNegotiation<'a> {
    /// A private copy. Its current refs are the visible ones.
    closures: CapturedVisibility,
    refs: &'a RepositoryRefs,
    likely: Vec<&'a str>,
    wants: Vec<Oid>,
    haves: Vec<Have>,
    /// Exact closures of those wants and haves that were ref tips.
    known: HashMap<Oid, Closure>,
    cancel: &'a CancellationToken,
}

/// One have, once each in the client's order.
struct Have {
    oid: Oid,
    /// Whether a visible ref reaches it, or `None` as long as nothing told.
    is_common: Option<bool>,
}

/// How a fetch response's pack is produced.
#[derive(Debug)]
pub enum FetchSelection {
    Planned(Box<PackPlan>),
    /// Git negotiates the response over local pinned packs.
    Native(NativeFetch),
}

impl FetchSelection {
    #[must_use]
    pub fn common_haves(&self) -> &[ObjectId] {
        match self {
            Self::Planned(plan) => &plan.common_haves,
            Self::Native(selection) => &selection.common_haves,
        }
    }
}

impl<'a> FetchNegotiation<'a> {
    /// Admit a request that sees `refs` of the view that `closures` belong to.
    ///
    /// Fails with [`ReadError::UnauthorizedObject`] unless a visible ref reaches
    /// every want.
    pub async fn open(
        closures: &CapturedVisibility,
        refs: &'a RepositoryRefs,
        wants: &[ObjectId],
        haves: &[ObjectId],
        cancel: &'a CancellationToken,
    ) -> ReadResult<Self> {
        let mut closures = closures.clone();
        if closures.ref_count() != refs.entries.len() {
            closures.retain_refs(|name| refs.find(name).is_some());
        }
        let haves = unique(haves.iter().copied())?;
        let haves = haves.into_iter().map(|oid| Have {
            oid,
            is_common: None,
        });
        let mut negotiation = Self {
            closures,
            refs,
            likely: Vec::new(),
            wants: unique(wants.iter().copied())?,
            haves: haves.collect(),
            known: HashMap::new(),
            cancel,
        };
        negotiation.authorize().await.map_err(read_error)?;
        Ok(negotiation)
    }

    /// Find what the visible tips tell about the request, and refuse hidden wants.
    async fn authorize(&mut self) -> Result<()> {
        let mut open = self.wants.iter().copied().collect::<HashSet<_>>();
        let haves = self.haves.iter().enumerate();
        let positions = haves
            .map(|(position, have)| (have.oid, position))
            .collect::<HashMap<_, _>>();
        let wants = open.clone();
        for reference in &self.refs.entries {
            for target in [Some(reference.target), reference.peeled] {
                let Some(target) = target else { continue };
                let target = raw(&target)?;
                open.remove(&target);
                if wants.contains(&target) && self.likely.len() < LIKELY_REFS {
                    self.likely.push(&reference.name);
                }
                if let Some(position) = positions.get(&target) {
                    self.haves[*position].is_common = Some(true);
                }
            }
        }
        self.likely
            .extend(self.refs.head.as_ref().map(|head| head.name.as_str()));
        self.learn_tips();

        // A want that moved on during the negotiation still lies in its ref.
        let open = open.into_iter().collect::<Vec<_>>();
        if self.visible(&open).await?.contains(&false) {
            return Err(Error::AuthorizationDenied);
        }
        let likely = self.likely.iter();
        let likely = likely.filter_map(|name| self.closures.closure(name));
        let likely = likely.collect::<Vec<_>>();
        let undecided = self.haves.iter_mut().take(RECOLLECTED_HAVES);
        for have in undecided.filter(|have| have.is_common.is_none()) {
            let mut answers = likely
                .iter()
                .map(|closure| self.closures.recollect(*closure, &have.oid));
            have.is_common = answers.any(|answer| answer == Some(true)).then_some(true);
        }
        Ok(())
    }

    /// Look up the closures of the wants and haves that are known tips by now.
    fn learn_tips(&mut self) {
        let wants = self.wants.iter().copied();
        let named = wants.chain(self.haves.iter().map(|have| have.oid));
        let closures = &self.closures;
        let known = named.filter_map(|tip| Some((tip, closures.closure_of(&tip)?)));
        self.known = known.collect();
    }

    /// Look up which haves lie in a visible ref, and list them in the client's order.
    pub async fn common_haves(&mut self) -> ReadResult<Vec<ObjectId>> {
        self.decide_haves().await.map_err(read_error)?;
        Ok(self.known_haves())
    }

    /// List the haves that are known to be common so far, in the client's order.
    #[must_use]
    pub fn known_haves(&self) -> Vec<ObjectId> {
        self.common().map(ObjectId::from).collect()
    }

    /// The haves that are known to be common so far.
    fn common(&self) -> impl Iterator<Item = Oid> + '_ {
        let haves = self.haves.iter();
        haves.filter_map(|have| (have.is_common == Some(true)).then_some(have.oid))
    }

    /// Look the open haves up in the refs that most likely reach them.
    ///
    /// A have that stays open does not count. Clients name commits of refs that are
    /// gone, and it would take the closures of all refs to rule one out. Without it the
    /// client names older commits, or gets some objects twice.
    async fn decide_haves(&mut self) -> Result<()> {
        let open = self.haves.iter().filter(|have| have.is_common.is_none());
        let open = open.map(|have| have.oid).collect::<Vec<_>>();
        let mut found = Vec::with_capacity(open.len());
        for oids in open.chunks(QUESTION) {
            let part = self.closures.find(oids, &self.likely, HAVE_CLOSURES);
            found.extend(stoppable(self.cancel, part).await?);
        }
        let mut found = found.into_iter();
        for have in &mut self.haves {
            if have.is_common.is_none() {
                have.is_common = found.next().flatten();
            }
        }
        Ok(())
    }

    /// Tell which objects a visible ref reaches.
    async fn visible(&self, oids: &[Oid]) -> Result<Vec<bool>> {
        let mut visible = Vec::with_capacity(oids.len());
        for oids in oids.chunks(QUESTION) {
            let found = self.closures.find(oids, &self.likely, usize::MAX);
            let found = stoppable(self.cancel, found).await?.into_iter();
            visible.extend(found.map(|found| found == Some(true)));
        }
        Ok(visible)
    }

    /// Tell whether every want reaches a common have, as Git asks before it lets
    /// the client stop naming more.
    pub async fn is_ready(&mut self) -> ReadResult<bool> {
        self.reaches_common().await.map_err(read_error)
    }

    async fn reaches_common(&mut self) -> Result<bool> {
        let mut open = Vec::new();
        for want in &self.wants {
            let closure = self.known.get(want).copied();
            let is_reached = |have: Oid| {
                closure.is_some_and(|want| self.closures.recollect(want, &have) == Some(true))
            };
            if !self.common().any(is_reached) {
                open.push(closure);
            }
        }
        if open.is_empty() {
            return Ok(true);
        }
        self.decide_haves().await?;
        let common = self.common().collect::<Vec<_>>();
        if common.is_empty() {
            return Ok(false);
        }
        // Nothing tells cheaply what a want reaches that never was a tip.
        for want in open.into_iter().flatten() {
            if !self.holds(&[want], &common).await?.contains(&true) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Tell which objects lie in any of some known closures.
    async fn holds(&self, closures: &[Closure], oids: &[Oid]) -> Result<Vec<bool>> {
        if closures.is_empty() {
            return Ok(vec![false; oids.len()]);
        }
        let mut held = Vec::with_capacity(oids.len());
        for oids in oids.chunks(QUESTION) {
            let found = self.closures.contains_in_any(closures, oids);
            held.extend(stoppable(self.cancel, found).await?);
        }
        Ok(held)
    }

    /// Drop the objects that any of some known closures holds.
    async fn without(&self, closures: &[Closure], oids: Vec<Oid>) -> Result<Vec<Oid>> {
        let held = self.holds(closures, &oids).await?;
        Ok(without(oids, held))
    }

    /// Select what the client lacks of the wants' closures.
    ///
    /// `request` is the one that this negotiation was opened for. Returns `None` if a
    /// client with a shallow boundary sent it, if its filter is sparse, or needs more
    /// than object types from a client with history, or if only Git can find the
    /// difference and the packs don't fit on this disk. [`crate::plan_upload_pack`] then
    /// selects it from the complete closures.
    pub async fn plan(
        mut self,
        repository: &RemoteGitRepository,
        request: &UploadPackRequest,
    ) -> ReadResult<Option<FetchSelection>> {
        let is_filtered = request.filter != UploadPackFilter::None;
        if !request.is_ordinary() || (is_filtered && !repository.tells_object_kinds()) {
            let names = self.refs.entries.iter();
            let names = names.map(|reference| reference.name.clone());
            let names = names.collect::<Vec<_>>();
            return plan_fresh_clone(repository, &names, request, self.cancel).await;
        }
        let started = Instant::now();
        let operation = repository
            .operation(OperationKind::UploadPack, self.cancel)
            .await?;
        let selected = self.select(&operation, request).await;
        let mut selected = operation.finish(selected).await.map_err(read_error)?;
        match &mut selected {
            Some((FetchSelection::Native(_), _))
                if !repository.can_fetch_natively().map_err(read_error)? =>
            {
                return Ok(None);
            }
            // The client lacks whatever a filter leaves out, and a clone has no more
            // than its response.
            Some((FetchSelection::Planned(plan), _))
                if !is_filtered && !plan.common_haves.is_empty() =>
            {
                let wants = self.wants.iter();
                let wanted = wants.filter_map(|want| self.known.get(want).copied());
                let completed = CompletedClosures::new(self.closures, wanted.collect());
                plan.completed = Some(completed);
            }
            _ => {}
        }
        if let Some((selection, strategy)) = &selected {
            let planned = match selection {
                FetchSelection::Planned(plan) => plan.object_ids.len(),
                FetchSelection::Native(_) => 0,
            };
            tracing::info!(
                telemetry_event = "visibility_plan",
                strategy,
                planned_objects = planned,
                visibility_plan_ms = started.elapsed().as_millis() as u64,
                "upload-pack object plan completed"
            );
        }
        Ok(selected.map(|(selection, _)| selection))
    }

    async fn select(
        &mut self,
        operation: &OperationContext,
        request: &UploadPackRequest,
    ) -> Result<Option<(FetchSelection, &'static str)>> {
        // A plan for the default branch leaves less for the branches that merge it.
        let main = self.refs.head.as_ref().map(|head| raw(&head.target));
        let main = main.transpose()?;
        self.wants.sort_by_key(|want| Some(*want) != main);

        let mut selected = Selected::default();
        let mut planned = Vec::new();
        let wants = self.take_blobs(operation, &mut selected).await?;
        let mut strategy = if wants.is_empty() {
            "wanted_blobs"
        } else {
            "recorded_changes"
        };
        let mut open = self.recorded(wants, &mut planned, &mut selected).await?;
        if !open.is_empty() {
            self.decide_haves().await?;
            if self.common().next().is_some() {
                self.recall(&open).await?;
                open = self.recorded(open, &mut planned, &mut selected).await?;
            } else {
                strategy = "complete_closures";
                self.complete(operation, &open, &[], &mut selected).await?;
                open.retain(|want| !selected.contains(want));
            }
        }
        if self.refine(operation, &mut selected).await? {
            strategy = "shortened_changes";
        }
        if !open.is_empty() {
            strategy = "commit_walk";
            let (held, tips, others) = self.held(&[]).await?;
            let walk = Walk {
                negotiation: &*self,
                operation,
                held: &held,
                newest: self.newest(operation, tips).await?,
                changes: None,
                commits: LONGEST_WALK,
            };
            let count = selected.objects.len();
            if !walk.run(&open, &others, &mut selected).await? {
                if !others.is_empty() || !open.iter().all(|want| self.known.contains_key(want)) {
                    let selection = FetchSelection::Native(self.native(request));
                    return Ok(Some((selection, "native_git")));
                }
                // A walk that gives up has selected commits without their content.
                selected.truncate(count);
                strategy = "complete_closures";
                self.complete(operation, &open, &held, &mut selected)
                    .await?;
            }
        }
        if request.filter != UploadPackFilter::None {
            let Some(kept) = self.filtered(operation, request, selected).await? else {
                return Ok(None);
            };
            selected = kept;
        }
        if request.include_tags {
            let tags = self.tags_of(&selected)?;
            self.add_tags(operation, tags, &mut selected).await?;
        }
        let objects = u64::try_from(selected.objects.len()).unwrap_or(u64::MAX);
        if objects > operation.max_logical_objects() {
            return Err(Error::LimitExceeded {
                limit: "upload-pack traversal objects",
                actual: objects,
                maximum: operation.max_logical_objects(),
            });
        }
        let object_ids = selected.objects.into_iter().map(ObjectId::from);
        let plan = PackPlan {
            wants: self.wants.iter().copied().map(ObjectId::from).collect(),
            common_haves: self.common().map(ObjectId::from).collect(),
            filter: request.filter.clone(),
            include_tags: request.include_tags,
            object_ids: object_ids.collect(),
            versions: selected.versions,
            completed: None,
            shallow: Vec::new(),
            unshallow: Vec::new(),
        };
        Ok(Some((FetchSelection::Planned(Box::new(plan)), strategy)))
    }

    /// Drop what the request's filter leaves out. Returns `None` if the packs don't tell
    /// the type of an object.
    ///
    /// A client can lack an object of a closure that it otherwise has, because it left
    /// that object out before. So a wanted object is sent in any case.
    async fn filtered(
        &self,
        operation: &OperationContext,
        request: &UploadPackRequest,
        selected: Selected,
    ) -> Result<Option<Selected>> {
        let objects = selected.objects.into_iter().map(ObjectId::from);
        let objects = objects.collect::<Vec<_>>();
        let kinds = operation.pinned_object_kinds(&objects).await?;
        let Some(kept) = keep_accepted(&self.refs.entries, request, objects, kinds) else {
            return Ok(None);
        };
        let kept = kept.iter().map(|oid| raw(oid));
        let mut selected = Selected {
            versions: selected.versions,
            ..Selected::default()
        };
        selected.extend(kept.collect::<Result<_>>()?);
        selected.extend(self.wants.clone());
        Ok(Some(selected))
    }

    /// Select the wanted blobs, and return the other wants.
    ///
    /// A client that left out content asks for it file by file later, and a walk
    /// would read each of these files.
    async fn take_blobs(
        &self,
        operation: &OperationContext,
        selected: &mut Selected,
    ) -> Result<Vec<Oid>> {
        let unknown = self.wants.iter();
        let unknown = unknown.filter(|want| !self.known.contains_key(*want));
        let unknown = unknown.copied().collect::<Vec<_>>();
        let ids = unknown.iter().copied().map(ObjectId::from);
        let ids = ids.collect::<Vec<_>>();
        let kinds = operation.pinned_object_kinds(&ids).await?;
        for (want, kind) in unknown.into_iter().zip(kinds) {
            if kind == Some(Kind::Blob) {
                selected.insert(want);
            }
        }
        let wants = self.wants.iter().filter(|want| !selected.contains(want));
        Ok(wants.copied().collect())
    }

    /// Select what recorded changes put between each want and what the client has
    /// or gets by an earlier plan. Returns the wants that this leaves open.
    async fn recorded(
        &mut self,
        wants: Vec<Oid>,
        planned: &mut Vec<Closure>,
        selected: &mut Selected,
    ) -> Result<Vec<Oid>> {
        let mut held = self.common_closures();
        held.extend(&*planned);
        let mut open = Vec::new();
        for want in wants {
            let closure = self.known.get(&want).copied();
            let nearest = closure.and_then(|closure| self.closures.nearest(closure, &held));
            let missing = match (closure, nearest) {
                (Some(closure), Some(have)) => {
                    let missing = self.closures.missing(closure, have, RECORDED_OBJECTS);
                    stoppable(self.cancel, missing).await?
                }
                _ => None,
            };
            let (Some(closure), Some(have), Some(missing)) = (closure, nearest, missing) else {
                open.push(want);
                continue;
            };
            // The client also has other history. Compare it only where the wanted
            // changes reach it, because each comparison can read many pages.
            let mut overlaps = false;
            for have in &mut self.haves {
                if missing.binary_search(&have.oid).is_ok() {
                    have.is_common = Some(true);
                    overlaps = true;
                }
            }
            selected.extend(if overlaps {
                let (others, ..) = self.held(&[have]).await?;
                self.without(&others, missing).await?
            } else {
                missing
            });
            held.push(closure);
            planned.push(closure);
        }
        Ok(open)
    }

    /// Walk the recorded changes, if few commits tell more about them.
    ///
    /// These changes start from an older tip that the client named. Its newer commits lie
    /// inside of them unless someone pushed exactly those. Returns true if the walk drops
    /// what the client has of the changes. In a large response, it also learns which
    /// objects are versions of each other.
    async fn refine(&self, operation: &OperationContext, selected: &mut Selected) -> Result<bool> {
        let mut common = self.common().peekable();
        let has_versions = common.peek().is_some();
        let has_versions = has_versions && RELATED_OBJECTS.contains(&selected.objects.len());
        let haves = common.filter(|have| selected.contains(have));
        let haves = haves.collect::<Vec<_>>();
        let commits = if has_versions {
            LONGEST_WALK
        } else {
            LONGEST_WALK.min(SHORTENING_COMMITS * haves.len())
        };
        if commits == 0 {
            return Ok(false);
        }
        let walk = Walk {
            negotiation: self,
            operation,
            held: &[],
            newest: i64::MIN,
            changes: Some(&*selected),
            commits,
        };
        let mut lacked = Selected::default();
        let is_complete = match walk.run(&self.wants, &haves, &mut lacked).await {
            // Other requests leave too little memory for what is not required.
            Err(error) if error.is_short_of_memory() => false,
            is_complete => is_complete?,
        };
        if !is_complete {
            return Ok(false);
        }
        if haves.is_empty() {
            selected.versions = lacked.versions;
            return Ok(false);
        }
        *selected = lacked;
        Ok(true)
    }

    /// List the closures of those common haves that are known tips.
    fn common_closures(&self) -> Vec<Closure> {
        let common = self.common();
        common
            .filter_map(|have| self.known.get(&have).copied())
            .collect()
    }

    /// Learn older tips until recorded changes connect each want with a common have.
    async fn recall(&mut self, wants: &[Oid]) -> Result<()> {
        let main = self.refs.head.as_ref().map(|head| head.name.clone());
        for want in wants {
            let origin = self.known.get(want);
            let origin = origin.and_then(|closure| self.closures.origin(*closure));
            let origin = origin.map(str::to_owned);
            for name in origin.iter().chain(&main) {
                while !self.is_connected(want) {
                    if !stoppable(self.cancel, self.closures.recall(name)).await? {
                        break;
                    }
                    self.learn_tips();
                }
            }
        }
        Ok(())
    }

    fn is_connected(&self, want: &Oid) -> bool {
        let nearest = |want| self.closures.nearest(want, &self.common_closures());
        self.known.get(want).copied().and_then(nearest).is_some()
    }

    /// Find a few closures that together hold most of what the client has beyond
    /// the closures `beyond`. Also returns their tips, and the common haves that none
    /// of them holds.
    async fn held(&self, beyond: &[Closure]) -> Result<(Vec<Closure>, Vec<Oid>, Vec<Oid>)> {
        let (mut closures, mut tips) = (Vec::new(), Vec::new());
        let mut open = self.without(beyond, self.common().collect()).await?;
        while closures.len() < HELD_CLOSURES {
            // The client names its newest history first.
            let known = open.iter().find_map(|have| self.known.get_key_value(have));
            let Some((tip, closure)) = known else {
                break;
            };
            closures.push(*closure);
            tips.push(*tip);
            open = self.without(&[*closure], open).await?;
        }
        Ok((closures, tips, open))
    }

    /// Find the time of the newest commit among some tips and what their tags name.
    async fn newest(&self, operation: &OperationContext, tips: Vec<Oid>) -> Result<i64> {
        let mut newest = i64::MIN;
        let mut open = tips;
        while !open.is_empty() {
            let mut nested = Vec::new();
            let read = self.read(operation, &open, |_, object| {
                match object.kind {
                    Kind::Commit => newest = newest.max(Commit::parse(object)?.time),
                    Kind::Tag => nested.push(raw(&tag(object)?.target())?),
                    Kind::Tree | Kind::Blob => {}
                }
                Ok(())
            });
            read.await?;
            open = nested;
        }
        Ok(newest)
    }

    /// Select from the known closures of `wants` what none of the `held` ones holds.
    ///
    /// Listing a closure takes time for each of its objects. Most refs lie in the
    /// history of others, so the first want and the branches spare the rest.
    async fn complete(
        &self,
        operation: &OperationContext,
        wants: &[Oid],
        held: &[Closure],
        selected: &mut Selected,
    ) -> Result<()> {
        let held = stoppable(self.cancel, self.closures.objects_in(held)).await?;
        let branches = self.refs.entries.iter();
        let branches = branches.filter(|reference| reference.name.starts_with("refs/heads/"));
        let branches = branches.map(|reference| raw(&reference.target));
        let branches = branches.collect::<Result<HashSet<_>>>()?;
        let (first, others) = wants.split_at(wants.len().min(1));
        let others = others.iter().copied();
        let (branches, others) = others.partition::<HashSet<_>, _>(|want| branches.contains(want));
        self.list(first, &held, selected).await?;
        self.list(&branches, &held, selected).await?;
        // Each tag has a closure of its own, but adds only itself to that of its commit.
        let mut tags = self.tags_of(selected)?;
        tags.retain(|tag| others.contains(tag));
        self.add_tags(operation, tags, selected).await?;
        self.list(&others, &held, selected).await
    }

    /// Select what the known closures of `wants` hold and the ascending list `held`
    /// lacks. A want that is selected already brings nothing more.
    async fn list(
        &self,
        wants: impl IntoIterator<Item = &Oid>,
        held: &[Oid],
        selected: &mut Selected,
    ) -> Result<()> {
        let open = wants.into_iter().filter(|want| !selected.contains(want));
        let closures = open.filter_map(|want| self.known.get(want).copied());
        let closures = closures.collect::<Vec<_>>();
        let objects = stoppable(self.cancel, self.closures.objects_in(&closures)).await?;
        selected.extend(beyond(objects, held));
        Ok(())
    }

    fn native(&self, request: &UploadPackRequest) -> NativeFetch {
        let tags = self.annotated_tags().filter(|_| request.include_tags);
        let included_tags = tags
            .map(|(target, peeled)| IncludedTag { target, peeled })
            .collect();
        NativeFetch {
            wants: self.wants.iter().copied().map(ObjectId::from).collect(),
            common_haves: self.common().map(ObjectId::from).collect(),
            filter: native_filter(&request.filter).flatten(),
            included_tags,
            ..NativeFetch::default()
        }
    }

    /// List the visible annotated tags, each with the object that it finally names.
    fn annotated_tags(&self) -> impl Iterator<Item = (ObjectId, ObjectId)> + '_ {
        let tags = self.refs.entries.iter();
        let tags = tags.filter(|reference| reference.name.starts_with("refs/tags/"));
        tags.filter_map(|reference| Some((reference.target, reference.peeled?)))
    }

    /// List the visible annotated tags whose final object is selected.
    fn tags_of(&self, selected: &Selected) -> Result<Vec<Oid>> {
        let mut tags = Vec::new();
        for (target, peeled) in self.annotated_tags() {
            if selected.contains(&raw(&peeled)?) {
                tags.push(raw(&target)?);
            }
        }
        Ok(tags)
    }

    /// Select annotated tags with the tags that they name.
    async fn add_tags(
        &self,
        operation: &OperationContext,
        mut open: Vec<Oid>,
        selected: &mut Selected,
    ) -> Result<()> {
        while !open.is_empty() {
            open.retain(|tag| selected.insert(*tag));
            let mut nested = Vec::new();
            let read = self.read(operation, &open, |_, object| {
                let tag = tag(object)?;
                if tag.target_kind == Kind::Tag {
                    nested.push(raw(&tag.target())?);
                }
                Ok(())
            });
            read.await?;
            open = nested;
        }
        Ok(())
    }

    /// Pass commits or tags to `visit` in their order. Only a part of them is in
    /// memory. Packs keep them together, so one read brings along what follows.
    async fn read(
        &self,
        operation: &OperationContext,
        mut oids: &[Oid],
        mut visit: impl FnMut(Oid, &RemoteGitObject) -> Result<()>,
    ) -> Result<()> {
        let mut size = READ_OBJECTS;
        while !oids.is_empty() {
            let (now, later) = oids.split_at(size.min(oids.len()));
            let Some(objects) = self.read_together(operation, now, true).await? else {
                size = now.len() / 2;
                continue;
            };
            for (oid, object) in now.iter().zip(&objects) {
                visit(*oid, object)?;
            }
            oids = later;
            size = READ_OBJECTS.min(2 * size);
        }
        Ok(())
    }

    /// Read objects at once, or return `None` if other requests leave too little
    /// memory for all of them. A single object fails then.
    async fn read_together(
        &self,
        operation: &OperationContext,
        oids: &[Oid],
        with_neighbors: bool,
    ) -> Result<Option<Vec<RemoteGitObject>>> {
        if self.cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let ids = oids.iter().copied().map(ObjectId::from);
        let ids = ids.collect::<Vec<_>>();
        let objects = if with_neighbors {
            operation.read_objects_ahead(&ids).await
        } else {
            operation.read_objects(&ids).await
        };
        match objects {
            Err(error) if oids.len() > 1 && error.is_short_of_memory() => Ok(None),
            objects => objects.map(Some),
        }
    }
}

/// The objects of one response, each once.
#[derive(Default)]
struct Selected {
    objects: Vec<Oid>,
    seen: HashSet<Oid>,
    /// Versions that walks met, newest first.
    versions: Vec<VersionPair>,
}

impl Selected {
    fn contains(&self, oid: &Oid) -> bool {
        self.seen.contains(oid)
    }

    fn insert(&mut self, oid: Oid) -> bool {
        let is_new = self.seen.insert(oid);
        if is_new {
            self.objects.push(oid);
        }
        is_new
    }

    fn extend(&mut self, oids: Vec<Oid>) {
        self.seen.reserve(oids.len());
        for oid in oids {
            self.insert(oid);
        }
    }

    /// Drop all but the first `count` objects.
    fn truncate(&mut self, count: usize) {
        for oid in self.objects.drain(count..) {
            self.seen.remove(&oid);
        }
    }
}

/// What a walk finds below the commits that the client lacks.
#[derive(Default)]
struct Content {
    /// Trees and blobs that the client may lack.
    objects: BTreeSet<Oid>,
    versions: Vec<VersionPair>,
}

/// A walk from wants back to what the client has.
///
/// What an earlier plan selected ends it too: the client gets that closure.
struct Walk<'a> {
    negotiation: &'a FetchNegotiation<'a>,
    operation: &'a OperationContext,
    /// Closures that the client has.
    held: &'a [Closure],
    /// The time of their newest tip. Unless a clock was wrong, they hold no newer commit.
    newest: i64,
    /// All that this walk can meet and the client may lack, if recorded changes tell it.
    changes: Option<&'a Selected>,
    /// Commits that this walk may read.
    commits: usize,
}

impl Walk<'_> {
    /// Select what `wants` reach beyond the held objects and beyond `haves`,
    /// whose own closures are not known. Returns false if that is too much to walk.
    async fn run(&self, wants: &[Oid], haves: &[Oid], selected: &mut Selected) -> Result<bool> {
        let (mut starts, mut trees, mut content) = (Vec::new(), Vec::new(), Content::default());
        let mut open = wants.to_vec();
        while !open.is_empty() {
            open.retain(|oid| !self.is_known(oid, selected));
            open = self.negotiation.without(self.held, open).await?;
            let mut nested = Vec::new();
            let read = self.read(&open, |oid, object| {
                match object.kind {
                    Kind::Commit => starts.push(oid),
                    Kind::Tree => trees.push(Candidate {
                        tree: oid,
                        parents: Vec::new(),
                    }),
                    Kind::Blob => {
                        content.objects.insert(oid);
                    }
                    Kind::Tag => {
                        nested.push(raw(&tag(object)?.target())?);
                        selected.insert(oid);
                    }
                }
                Ok(())
            });
            read.await?;
            open = nested;
        }
        let Some(commits) = self.new_commits(starts, haves, selected).await? else {
            return Ok(false);
        };
        trees.extend(commits);
        if !self.new_content(trees, &mut content, selected).await? {
            return Ok(false);
        }
        let mut objects = content.objects.into_iter().collect::<Vec<_>>();
        objects.retain(|oid| !self.is_known(oid, selected));
        if objects.len() > SOUGHT_OBJECTS {
            // The client can have content without the commits that brought it, for example
            // by a backport. Many objects are looked up only where they replace nothing.
            // The others mostly go out as small differences.
            let newer = content.versions.iter().map(|pair| pair.newer);
            let newer = newer.collect::<HashSet<_>>();
            let replaces = |oid: &Oid| newer.contains(&ObjectId::from(*oid));
            let (replacing, others) = objects.into_iter().partition(replaces);
            selected.extend(replacing);
            objects = others;
        }
        selected.extend(self.negotiation.without(self.held, objects).await?);
        selected.versions.extend(content.versions);
        Ok(true)
    }

    /// Whether memory tells that the client has an object or gets it by an earlier plan.
    fn is_known(&self, oid: &Oid, selected: &Selected) -> bool {
        let is_unchanged = self.changes.is_some_and(|changes| !changes.contains(oid));
        is_unchanged || selected.contains(oid)
    }

    async fn read(
        &self,
        oids: &[Oid],
        visit: impl FnMut(Oid, &RemoteGitObject) -> Result<()>,
    ) -> Result<()> {
        self.negotiation.read(self.operation, oids, visit).await
    }

    /// Select the commits that the client lacks, and return their trees.
    ///
    /// Commits pass newest first, as in Git, so that the walk from `haves` mostly
    /// marks an ancestor before the walk from `starts` meets it. A look into the held
    /// closures takes longer than a step. So the walk goes on meanwhile, up to about
    /// twice as far as it has to, and looks up several commits at once.
    async fn new_commits(
        &self,
        starts: Vec<Oid>,
        haves: &[Oid],
        selected: &mut Selected,
    ) -> Result<Option<Vec<Candidate>>> {
        let mut commits = HashMap::<Oid, Commit>::new();
        let mut links = 0;
        // Commits whose closures the client has or gets by an earlier plan.
        let mut held = haves.iter().copied().collect::<HashSet<_>>();
        let mut open = starts;
        open.extend(haves);
        let mut met = HashSet::new();
        open.retain(|oid| met.insert(*oid));
        let mut queue = BinaryHeap::new();
        let (mut unsought, mut sought) = (Vec::new(), 0);
        let (mut newest, mut trusted) = (self.newest, SOUGHT_OBJECTS);
        let mut past = 0;
        loop {
            // The walk ends at these commits, so it need not read them.
            open.retain(|oid| {
                let is_held = self.is_known(oid, selected);
                if is_held {
                    held.insert(*oid);
                }
                !is_held
            });
            if commits.len() + open.len() > self.commits {
                return Ok(None);
            }
            let read = self.read(&open, |oid, object| {
                // A client can also name a tag, which ends no walk of commits.
                if object.kind == Kind::Commit && links <= WALK_PARENTS {
                    let commit = Commit::parse(object)?;
                    links += commit.parents.len();
                    queue.push((commit.time, oid));
                    if commit.time <= newest && !held.contains(&oid) {
                        unsought.push(oid);
                    }
                    commits.insert(oid, commit);
                }
                Ok(())
            });
            read.await?;
            if links > WALK_PARENTS {
                return Ok(None);
            }
            open.clear();
            if commits.len() > trusted {
                // If a tip of the client has a date that is too old, the walk passes by all
                // that the client has. So look up now and then where it got to.
                trusted *= 4;
                let ahead = queue.iter().map(|(_, oid)| *oid);
                let ahead = ahead.filter(|oid| !held.contains(oid)).collect::<Vec<_>>();
                let found = self.negotiation.holds(self.held, &ahead).await?;
                if found.contains(&true) {
                    newest = i64::MAX;
                    let passed = commits.keys().filter(|oid| !held.contains(*oid));
                    unsought = passed.copied().collect();
                }
            }
            let is_past = |held: &HashSet<_>, queue: &BinaryHeap<(i64, Oid)>| {
                queue.iter().all(|(_, oid)| held.contains(oid))
            };
            if unsought.len() > SOUGHT_OBJECTS.min(sought) || is_past(&held, &queue) {
                sought += unsought.len();
                let found = self.negotiation.holds(self.held, &unsought).await?;
                let found = unsought.drain(..).zip(found);
                let found = found.filter_map(|(oid, is_held)| is_held.then_some(oid));
                // The closures tell all that these commits lead to. So the walk ends here,
                // and need not mark that for other commits, as it does from `haves`.
                let mut ends = HashSet::new();
                hold(&mut ends, found.collect(), &commits);
                queue.retain(|(_, oid)| !ends.contains(oid));
                held.extend(ends);
            }
            if is_past(&held, &queue) {
                // Some clocks are wrong. So a commit that the client has can still lead
                // to one that counts as new, unless it is older.
                let new = commits.iter().filter(|(oid, _)| !held.contains(*oid));
                let oldest = new.map(|(_, commit)| commit.time).min();
                let next = queue.peek().map(|(time, _)| *time);
                if oldest.is_none() || next < oldest || past == WALK_PAST {
                    break;
                }
                past += 1;
            }
            let mut has_new = false;
            for _ in 0..WALK_COMMITS {
                let Some((_, oid)) = queue.peek().copied() else {
                    break;
                };
                // The parents of a commit that the client has tell nothing as long
                // as newer commits are open that it lacks.
                if held.contains(&oid) && has_new {
                    break;
                }
                has_new |= !held.contains(&oid);
                queue.pop();
                let Some(commit) = commits.get(&oid) else {
                    continue;
                };
                open.extend(commit.parents.iter().filter(|parent| met.insert(**parent)));
                if held.contains(&oid) {
                    hold(&mut held, commit.parents.clone(), &commits);
                }
            }
        }
        let new = commits.iter().filter(|(oid, _)| !held.contains(*oid));
        let mut new = new.collect::<Vec<_>>();
        // The versions of a directory follow each other, so that reads share them.
        new.sort_unstable_by_key(|(oid, commit)| (Reverse(commit.time), **oid));
        let parents = new.iter().flat_map(|(_, commit)| commit.compared());
        let unread = parents.filter(|parent| !commits.contains_key(*parent));
        let unread = unread.copied().collect::<BTreeSet<_>>();
        let unread = unread.into_iter().collect::<Vec<_>>();
        let known = commits.iter().map(|(oid, commit)| (*oid, commit.tree));
        let mut roots = known.collect::<HashMap<_, _>>();
        let read = self.read(&unread, |oid, object| {
            roots.insert(oid, Commit::parse(object)?.tree);
            Ok(())
        });
        read.await?;
        let candidates = new.into_iter().map(|(oid, commit)| {
            selected.insert(*oid);
            let parents = commit.compared();
            Candidate::new(
                commit.tree,
                parents.filter_map(|oid| roots.get(oid).copied()),
            )
        });
        Ok(Some(candidates.collect()))
    }

    /// Select the trees that the client lacks, and find the blobs that it may lack.
    ///
    /// An entry that a parent has at the same path lies in the closure of that
    /// parent. The client has that closure or gets it with this response. This
    /// proves only what a commit takes from its own parents. A tree that comes
    /// back later in the history is compared once more with the parents there:
    /// else each of two trees could leave the entries of both to the other one.
    ///
    /// Returns false if there are too many trees to compare. A comparison with
    /// fewer parents than there are only sends more.
    async fn new_content(
        &self,
        mut level: Vec<Candidate>,
        content: &mut Content,
        selected: &mut Selected,
    ) -> Result<bool> {
        let mut compared = HashSet::new();
        level.retain(|candidate| {
            !candidate.parents.contains(&candidate.tree) && compared.insert(candidate.clone())
        });
        let mut size = READ_OBJECTS;
        while !level.is_empty() {
            level.retain(|candidate| !self.is_known(&candidate.tree, selected));
            // A tree that replaces another one is mostly new, and comparing the two takes
            // less time than a look into the closures. Only they tell that a directory
            // just moved, or else all of its files would be read as new ones.
            let placed = level
                .iter()
                .filter(|candidate| candidate.parents.is_empty());
            let placed = placed.map(|candidate| candidate.tree).collect::<Vec<_>>();
            let moved = self.negotiation.holds(self.held, &placed).await?;
            let mut moved = moved.into_iter();
            level.retain(|candidate| {
                !candidate.parents.is_empty() || !moved.next().unwrap_or_default()
            });
            let trees = level.iter().map(|candidate| candidate.tree);
            content.objects.extend(trees);

            let mut next = Vec::new();
            let mut open = level.as_slice();
            while !open.is_empty() {
                let mut trees = HashSet::<&Oid>::new();
                let fitting = open.iter().take_while(|candidate| {
                    trees.extend(candidate.trees());
                    trees.len() <= size
                });
                let (now, later) = open.split_at(fitting.count().max(1));
                // One candidate alone may have to do with fewer parents.
                let trees = now
                    .iter()
                    .flat_map(|candidate| candidate.trees().take(size));
                let trees = trees.copied().collect::<BTreeSet<_>>();
                let trees = trees.into_iter().collect::<Vec<_>>();
                let read = self
                    .negotiation
                    .read_together(self.operation, &trees, false);
                let Some(read) = read.await? else {
                    size = trees.len() / 2;
                    continue;
                };
                let trees = trees.iter().zip(&read).collect::<HashMap<_, _>>();
                for candidate in now {
                    tokio::task::consume_budget().await;
                    let nested = candidate.compare(&trees, content)?;
                    next.extend(
                        nested
                            .into_iter()
                            .filter(|new| compared.insert(new.clone())),
                    );
                    if compared.len() > WALK_TREES {
                        return Ok(false);
                    }
                }
                open = later;
                size = READ_OBJECTS.min(2 * size);
            }
            level = next;
        }
        Ok(true)
    }
}

/// Add commits to `held`, with all that they lead to among those in `commits`.
fn hold(held: &mut HashSet<Oid>, mut open: Vec<Oid>, commits: &HashMap<Oid, Commit>) {
    while let Some(oid) = open.pop() {
        if held.insert(oid)
            && let Some(commit) = commits.get(&oid)
        {
            open.extend(&commit.parents);
        }
    }
}

struct Commit {
    time: i64,
    tree: Oid,
    /// Each parent once.
    parents: Vec<Oid>,
}

impl Commit {
    fn parse(object: &RemoteGitObject) -> Result<Self> {
        let invalid = || corrupt(CorruptionStage::Commit);
        if object.kind != Kind::Commit {
            return Err(invalid());
        }
        let commit = CommitRef::from_bytes(&object.data, gix_hash::Kind::Sha1);
        let commit = commit.map_err(|_| invalid())?;
        Ok(Self {
            time: commit.time().map_err(|_| invalid())?.seconds,
            tree: raw(&commit.tree())?,
            parents: unique(commit.parents())?,
        })
    }

    /// The parents that the content of this commit is compared with.
    fn compared(&self) -> impl Iterator<Item = &Oid> {
        self.parents.iter().take(COMPARED_PARENTS)
    }
}

/// A tree with the trees at its path in the parents of its commit.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Candidate {
    tree: Oid,
    /// Each tree once, in the order of their IDs.
    parents: Vec<Oid>,
}

impl Candidate {
    fn new(tree: Oid, parents: impl IntoIterator<Item = Oid>) -> Self {
        let mut parents = parents.into_iter().collect::<Vec<_>>();
        parents.sort_unstable();
        parents.dedup();
        Self { tree, parents }
    }

    /// The tree itself first.
    fn trees(&self) -> impl Iterator<Item = &Oid> {
        std::iter::once(&self.tree).chain(&self.parents)
    }

    /// Add the blobs that the tree has and none of its parents in `trees` has, and
    /// return such directories. Also add what the tree and these blobs replace.
    fn compare(
        &self,
        trees: &HashMap<&Oid, &RemoteGitObject>,
        content: &mut Content,
    ) -> Result<Vec<Self>> {
        let pair = |newer: Oid, older: Oid| VersionPair {
            newer: newer.into(),
            older: older.into(),
        };
        let older = self.parents.iter().copied();
        content
            .versions
            .extend(older.map(|older| pair(self.tree, older)));
        let mut parents = Vec::with_capacity(self.parents.len());
        for parent in self.parents.iter().filter_map(|parent| trees.get(parent)) {
            parents.push(entries(parent)?.peekable());
        }
        let Some(tree) = trees.get(&self.tree) else {
            return Err(corrupt(CorruptionStage::Tree));
        };
        let (mut nested, mut found) = (Vec::new(), Vec::new());
        for entry in entries(tree)? {
            let entry = entry?;
            found.clear();
            for parent in &mut parents {
                found.extend(find(parent, &entry)?);
            }
            let oid = raw(entry.oid)?;
            if found.contains(&oid) {
                continue;
            }
            if !entry.mode.is_tree() {
                content.objects.insert(oid);
                let older = found.iter().copied();
                content.versions.extend(older.map(|older| pair(oid, older)));
                continue;
            }
            nested.push(Self::new(oid, found.iter().copied()));
        }
        Ok(nested)
    }
}

fn tag(object: &RemoteGitObject) -> Result<TagRef<'_>> {
    let tag = TagRef::from_bytes(&object.data, gix_hash::Kind::Sha1);
    tag.map_err(|_| corrupt(CorruptionStage::Tag))
}

/// List the entries of a tree in Git's order, apart from submodules, whose commits
/// belong to other repositories.
fn entries(tree: &RemoteGitObject) -> Result<impl Iterator<Item = Result<EntryRef<'_>>>> {
    if tree.kind != Kind::Tree {
        return Err(corrupt(CorruptionStage::Tree));
    }
    let entries = TreeRefIter::from_bytes(&tree.data, gix_hash::Kind::Sha1);
    let entries = entries.map(|entry| entry.map_err(|_| corrupt(CorruptionStage::Tree)));
    Ok(entries.filter(|entry| !entry.as_ref().is_ok_and(|entry| entry.mode.is_commit())))
}

/// Pass the entries of a tree that sort before `entry`, and return the object
/// that the tree has in its place. A file and a directory are never the same.
fn find<'a>(
    tree: &mut Peekable<impl Iterator<Item = Result<EntryRef<'a>>>>,
    entry: &EntryRef<'_>,
) -> Result<Option<Oid>> {
    while let Some(other) = tree.next_if(|other| other.as_ref().map_or(true, |other| other < entry))
    {
        other?;
    }
    match tree.peek() {
        Some(Ok(other)) if other.cmp(entry).is_eq() => raw(other.oid).map(Some),
        _ => Ok(None),
    }
}

/// Decode object IDs, each once in their first order.
fn unique(oids: impl IntoIterator<Item = ObjectId>) -> Result<Vec<Oid>> {
    let mut seen = HashSet::new();
    let mut unique = Vec::new();
    for oid in oids {
        let oid = raw(&oid)?;
        if seen.insert(oid) {
            unique.push(oid);
        }
    }
    Ok(unique)
}

fn without(mut oids: Vec<Oid>, held: Vec<bool>) -> Vec<Oid> {
    let mut held = held.into_iter();
    oids.retain(|_| !held.next().unwrap_or_default());
    oids
}

/// Drop the objects that `held` lists too. Both lists are in ascending order.
fn beyond(mut oids: Vec<Oid>, held: &[Oid]) -> Vec<Oid> {
    let mut held = held.iter().peekable();
    oids.retain(|oid| {
        while held.next_if(|other| *other < oid).is_some() {}
        held.peek() != Some(&oid)
    });
    oids
}

fn raw(oid: &gix_hash::oid) -> Result<Oid> {
    let oid = oid.as_bytes().try_into();
    oid.map_err(|_| corrupt(CorruptionStage::Locator))
}

fn corrupt(stage: CorruptionStage) -> Error {
    Error::Corrupt { stage }
}

fn read_error(error: Error) -> ReadError {
    match error {
        Error::AuthorizationDenied => ReadError::UnauthorizedObject,
        error => error.into(),
    }
}

/// Finish one read of closures unless the request is cancelled.
async fn stoppable<T>(
    cancel: &CancellationToken,
    read: impl Future<Output = crab_metadata::error::Result<T>>,
) -> Result<T> {
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(Error::Cancelled),
        result = read => Ok(result?),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn object(kind: Kind, data: Vec<u8>) -> RemoteGitObject {
        RemoteGitObject {
            oid: ObjectId::null(gix_hash::Kind::Sha1),
            kind,
            data: data.into(),
            chain: None,
        }
    }

    fn tree(entries: &[(&str, &str, u8)]) -> RemoteGitObject {
        let mut data = Vec::new();
        for (mode, name, oid) in entries {
            data.extend(format!("{mode} {name}\0").bytes());
            data.extend([*oid; 20]);
        }
        object(Kind::Tree, data)
    }

    #[test]
    fn a_tree_brings_what_no_parent_has_in_the_same_place() {
        let parent = tree(&[
            ("100644", "file", 1),
            ("160000", "module", 2),
            ("40000", "moved", 3),
            ("100644", "same", 4),
        ]);
        let other = tree(&[("40000", "both", 5), ("100644", "file", 6)]);
        let new = tree(&[
            ("40000", "both", 7),
            ("100755", "file", 6),
            // A submodule had the ID that this file has now.
            ("100644", "module", 2),
            ("100644", "moved", 3),
            ("160000", "other", 8),
            ("100644", "same", 4),
        ]);
        let candidate = Candidate::new([10; 20], [[12; 20], [11; 20], [12; 20]]);
        let trees = [&new, &parent, &other];
        let trees = candidate.trees().zip(trees).collect::<HashMap<_, _>>();
        let mut content = Content::default();
        let nested = candidate.compare(&trees, &mut content).unwrap();
        assert_eq!(content.objects, BTreeSet::from([[2; 20], [3; 20]]));
        assert_eq!(nested, [Candidate::new([7; 20], [[5; 20]])]);
    }

    #[test]
    fn a_tree_names_what_it_and_its_new_files_replace() {
        let parent = tree(&[("40000", "both", 1), ("100644", "file", 2)]);
        let other = tree(&[("100644", "file", 3), ("40000", "kind", 4)]);
        let new = tree(&[
            ("40000", "both", 5),
            ("100755", "file", 6),
            // A file does not replace a directory.
            ("100644", "kind", 7),
        ]);
        let candidate = Candidate::new([10; 20], [[11; 20], [12; 20]]);
        let trees = [&new, &parent, &other];
        let trees = candidate.trees().zip(trees).collect::<HashMap<_, _>>();
        let mut content = Content::default();
        candidate.compare(&trees, &mut content).unwrap();
        let versions = content.versions.iter();
        let versions = versions.map(|pair| [pair.newer, pair.older].map(|oid| oid.as_bytes()[0]));
        assert_eq!(
            versions.collect::<Vec<_>>(),
            [[10, 11], [10, 12], [6, 2], [6, 3]]
        );
    }

    #[test]
    fn objects_beyond_an_ascending_list_are_those_that_it_lacks() {
        let list = |digits: &[u8]| digits.iter().map(|digit| [*digit; 20]).collect::<Vec<_>>();
        let left = beyond(list(&[1, 3, 4, 6, 8]), &list(&[0, 1, 2, 4, 5, 9]));
        assert_eq!(left, list(&[3, 6, 8]));
        assert_eq!(beyond(list(&[1, 2]), &[]), list(&[1, 2]));
    }

    #[test]
    fn a_dropped_object_can_be_selected_again() {
        let mut selected = Selected::default();
        selected.extend(vec![[1; 20], [2; 20], [1; 20], [3; 20]]);
        selected.truncate(1);
        assert_eq!(selected.objects, [[1; 20]]);
        assert!(selected.insert([3; 20]));
        assert!(!selected.insert([1; 20]));
    }

    #[test]
    fn a_commit_counts_each_parent_once() {
        let parent = |digit: &str| format!("parent {}\n", digit.repeat(40));
        let parents = [parent("2"), parent("1"), parent("2")].concat();
        let person = "Test <test@example.invalid> 1700000000 +0000";
        let tree = "3".repeat(40);
        let commit =
            format!("tree {tree}\n{parents}author {person}\ncommitter {person}\n\nmerge\n");
        let commit = Commit::parse(&object(Kind::Commit, commit.into_bytes())).unwrap();
        assert_eq!(commit.parents, [[0x22; 20], [0x11; 20]]);
    }
}
