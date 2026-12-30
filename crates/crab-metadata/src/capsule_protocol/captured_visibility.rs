//! Captured visibility closure layers; physical presence never grants membership.
use super::pointer::paged::MAX_CATALOG_BYTES;
use crate::capsule_protocol::{
    CapsuleControl, CapsuleTransaction, CapsuleVisibilityDelta, CapsuleVisibilityReader,
    LayeredVisibilityReader, RecordedStep, VisibilityChange, VisibilityEditHeader,
};
use crate::error::{MetadataError, Result};
use crate::git_visibility::{
    GitVisibilityEdit, GitVisibilityIndex, GitVisibilityOid, decode_oid, encode_oid,
};
use crate::pages::PageWork;
use crate::shared_collections::{SharedList, SharedRows};
use crab_storage::Store;
use futures_util::StreamExt;
use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use tokio::sync::OnceCell;

/// Tip evidence reads in flight while one many-ref control applies.
const TIP_READS: usize = 16;

/// Largest edit that a layer answers from memory instead of its pages.
///
/// An ordinary push changes a few objects, and one ref can own thousands of
/// layers. A branch from an older commit also removes what its base gained since.
const LOADED_EDIT: u64 = 16 * 1024;

/// The same for a complete closure. A repository can have one for every ref, so the
/// pages of larger ones stay on demand.
const LOADED_CLOSURE: u64 = 1024;

/// Changed objects one capture keeps in memory. Later edits stay paged.
const LOADED_OBJECTS: u64 = 1 << 20;

/// Recorded steps that one [`CapturedVisibility::recall`] adds at first. Each
/// further one doubles what is known.
const RECALLED_STEPS: u32 = 256;

/// Recorded steps of one ref that a capture can recall.
const MAX_RECALLED_STEPS: u32 = 8 * 1024;

/// Checkpoint closures that a question about all refs asks at first. A repository can
/// have thousands, and the ones that changed last mostly tell. Each further group is
/// eight times as large.
const ASKED_CLOSURES: usize = 64;

/// Objects that do not count as part of a closure.
type Removed = HashSet<GitVisibilityOid>;

/// Reconcile captured controls against complete or paged visibility evidence.
#[expect(clippy::large_enum_variant, reason = "one value per open view")]
#[derive(Clone)]
pub enum VisibilityReconciliation {
    Complete(GitVisibilityIndex),
    Paged(Arc<CapturedVisibility>),
}

impl From<GitVisibilityIndex> for VisibilityReconciliation {
    fn from(index: GitVisibilityIndex) -> Self {
        Self::Complete(index)
    }
}

impl VisibilityReconciliation {
    /// Check batched object membership in any current captured ref, in requested order.
    ///
    /// Retained dictionary entries alone do not grant membership. Query output
    /// and each paged lookup retain the metadata byte bounds; missing proof errors.
    pub async fn contains_any(&self, oids: &[[u8; 20]]) -> Result<Vec<bool>> {
        match self {
            Self::Complete(index) => {
                admit_query(oids)?;
                Ok(oids
                    .iter()
                    .map(|oid| index.contains_hex_in_any_ref(&encode_oid(oid)))
                    .collect())
            }
            Self::Paged(index) => {
                let found = index.find(oids, &[], usize::MAX).await?.into_iter();
                Ok(found.map(|found| found == Some(true)).collect())
            }
        }
    }

    /// Whether this capture holds a closure for `name`.
    #[must_use]
    pub fn contains_ref(&self, name: &str) -> bool {
        match self {
            Self::Complete(index) => index.contains_ref(name),
            Self::Paged(index) => index.refs.contains_key(name),
        }
    }

    /// Whether this capture holds a closure for every key of `refs` and no other.
    #[must_use]
    pub fn covers<T>(&self, refs: &BTreeMap<String, T>) -> bool {
        match self {
            Self::Complete(index) => {
                index.ref_count() == refs.len() && refs.keys().all(|name| index.contains_ref(name))
            }
            Self::Paged(index) => index.refs.keys().eq(refs.keys()),
        }
    }

    /// Prepare for `controls`, which extend the state that `refs` describes.
    ///
    /// A complete index holds only current closures. It also keeps the ones that
    /// a control borrows, because their refs can move on first. The paged form
    /// keeps every closure anyway.
    pub(super) fn keep_bases<'a>(
        &mut self,
        controls: impl Iterator<Item = &'a CapsuleControl>,
        refs: &BTreeMap<String, String>,
    ) -> Result<()> {
        let Self::Complete(index) = self else {
            return Ok(());
        };
        let mut tips = BTreeSet::new();
        for control in controls {
            tips.extend(borrowed_tips(control.visibility_delta()?)?);
        }
        index.keep_bases(tips, refs)
    }

    /// Release what [`Self::keep_bases`] kept.
    pub(super) fn drop_bases(&mut self) {
        if let Self::Complete(index) = self {
            index.drop_bases();
        }
    }

    /// Check expected ref values and captured prior-closure availability.
    pub async fn ready(
        &self,
        control: &CapsuleControl,
        refs: &BTreeMap<String, String>,
    ) -> Result<bool> {
        match self {
            Self::Complete(index) => visibility_is_ready(
                control.transaction(),
                control.visibility_delta()?,
                refs,
                index,
            ),
            Self::Paged(index) => index.ready(control, refs).await,
        }
    }

    /// Apply one authenticated control without widening to mutable ref state.
    pub async fn apply(&mut self, control: &CapsuleControl) -> Result<()> {
        match self {
            Self::Complete(index) if control.has_visibility() => {
                apply_transaction_visibility_index(
                    control.transaction(),
                    control.visibility_delta()?,
                    index,
                )
            }
            Self::Complete(index) => {
                // A deletion-only capsule has no visibility payload. Its ref
                // closure must still disappear before another control borrows it.
                for edit in control.transaction().edits() {
                    if edit.new_oid().is_none() {
                        index.remove_ref(edit.ref_name());
                    }
                }
                Ok(())
            }
            Self::Paged(index) => Arc::make_mut(index).apply(control).await,
        }
    }
}

fn admit_query(oids: &[[u8; 20]]) -> Result<()> {
    let bytes = u64::try_from(oids.len())
        .ok()
        .and_then(|n| n.checked_mul(64))
        .ok_or_else(|| corrupt_path("captured visibility", "query size overflows"))?;
    PageWork::new(MAX_CATALOG_BYTES, 0).admit_materialized(bytes)
}

/// The exact closure of `tip`, as its difference from the closure of `parent`.
struct Layer {
    tip: [u8; 20],
    parent: Option<usize>,
    evidence: Evidence,
    /// How many layers this closure builds on.
    depth: usize,
    /// The sum of their sizes and its own.
    total: u64,
    /// One of these layers, or this one without any. Such jumps lead to each of them
    /// in a few steps.
    jump: usize,
    /// The newest layer of this closure, itself included, whose changes are not in
    /// [`CapturedVisibility::changes`].
    unindexed: Option<usize>,
}

impl Layer {
    /// The closure that this one differs from by as many objects as its evidence lists.
    fn base(&self) -> Option<usize> {
        self.parent.filter(|_| !self.evidence.replaces())
    }

    /// Where to look for an object that this layer, number `index`, does not name. If
    /// its changes are indexed, one question covers all layers up to there.
    fn next(&self, index: usize) -> Option<usize> {
        if self.unindexed == Some(index) {
            self.base()
        } else {
            self.unindexed
        }
    }
}

/// One exact closure of a [`CapturedVisibility`]. Later copies of it hold it too.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Closure(usize);

enum Evidence {
    /// The named ref's closure in the captured checkpoint.
    Initial {
        name: String,
        count: u64,
    },
    Loaded {
        changes: Changes,
        replaces: bool,
    },
    Paged {
        reader: Arc<CapsuleVisibilityReader>,
        header: Arc<VisibilityEditHeader>,
    },
    /// The older side of a step that the checkpoint recorded for one ref.
    Recalled {
        reader: Arc<LayeredVisibilityReader>,
        step: Box<RecordedStep>,
        changes: OnceCell<Changes>,
    },
}

impl Evidence {
    fn replaces(&self) -> bool {
        match self {
            Self::Loaded { replaces, .. } => *replaces,
            Self::Paged { header, .. } => header.replaces(),
            Self::Initial { .. } | Self::Recalled { .. } => false,
        }
    }

    /// Count the changed objects, or all of a checkpoint closure.
    fn size(&self) -> u64 {
        match self {
            Self::Initial { count, .. } => *count,
            Self::Loaded { changes, .. } => (changes.added.len() + changes.removed.len()) as u64,
            Self::Paged { header, .. } => {
                u64::from(header.added_count()) + u64::from(header.removed_count())
            }
            Self::Recalled { step, .. } => step.object_count(),
        }
    }

    /// Read both complete change sets, or `None` for a checkpoint closure.
    async fn changes(&self, store: &Store) -> Result<Option<Cow<'_, Changes>>> {
        Ok(match self {
            Self::Initial { .. } => None,
            Self::Loaded { changes, .. } => Some(Cow::Borrowed(changes)),
            Self::Paged { reader, header } => {
                Some(Cow::Owned(Changes::load(reader, store, header).await?))
            }
            Self::Recalled {
                reader,
                step,
                changes,
            } => {
                let load = || async {
                    let removed = reader.recorded_objects(store, step).await?;
                    let added = Vec::new();
                    Ok::<_, MetadataError>(Changes { added, removed })
                };
                Some(Cow::Borrowed(changes.get_or_try_init(load).await?))
            }
        })
    }

    /// Tell whether these changes added each object, or `None` if they do not name it.
    async fn lookup(&self, store: &Store, oids: &[[u8; 20]]) -> Result<Vec<Option<bool>>> {
        if oids.is_empty() {
            return Ok(Vec::new());
        }
        let changes = if let Self::Paged { reader, header } = self {
            let changes = reader.lookup(store, header.name(), oids).await?;
            changes
                .ok_or_else(|| corrupt_path("capsule Git visibility", "required edit is absent"))?
        } else {
            let changes = self.changes(store).await?;
            let change = |oid| changes.as_ref().and_then(|changes| changes.get(oid));
            oids.iter().map(change).collect()
        };
        let is_added = |change| change == VisibilityChange::Added;
        let changes = changes.into_iter();
        Ok(changes.map(|change| change.map(is_added)).collect())
    }
}

/// Both complete change sets of one edit, in ascending order and disjoint.
#[derive(Clone)]
struct Changes {
    added: Vec<[u8; 20]>,
    removed: Vec<[u8; 20]>,
}

impl Changes {
    async fn load(
        reader: &CapsuleVisibilityReader,
        store: &Store,
        header: &VisibilityEditHeader,
    ) -> Result<Self> {
        let mut added = reader
            .changed(store, header, VisibilityChange::Added)
            .await?;
        let mut removed = reader
            .changed(store, header, VisibilityChange::Removed)
            .await?;
        added.sort_unstable();
        removed.sort_unstable();
        if removed.iter().any(|oid| added.binary_search(oid).is_ok()) {
            return Err(corrupt_path(
                "capsule Git visibility",
                "visibility object has conflicting sets",
            ));
        }
        Ok(Self { added, removed })
    }

    fn get(&self, oid: &[u8; 20]) -> Option<VisibilityChange> {
        if self.added.binary_search(oid).is_ok() {
            Some(VisibilityChange::Added)
        } else if self.removed.binary_search(oid).is_ok() {
            Some(VisibilityChange::Removed)
        } else {
            None
        }
    }
}

#[derive(Clone)]
enum Initial {
    Complete(Arc<GitVisibilityIndex>),
    Paged(Arc<LayeredVisibilityReader>),
}

impl Initial {
    /// Find objects in the checkpoint's dictionary. No closure holds one that it lacks.
    async fn ordinals(&self, store: &Store, oids: &[[u8; 20]]) -> Result<Vec<Option<u32>>> {
        match self {
            Self::Complete(index) => {
                let ordinal = |oid| index.retains(oid).then_some(0);
                Ok(oids.iter().map(ordinal).collect())
            }
            Self::Paged(reader) => reader.ordinals(store, oids).await,
        }
    }

    /// List what the closures of some refs hold together. Each name comes with objects
    /// that do not count as its own.
    async fn objects(&self, store: &Store, refs: Vec<(&str, Removed)>) -> Result<Vec<[u8; 20]>> {
        let index = match self {
            Self::Complete(index) => index,
            Self::Paged(reader) => return reader.objects_in_refs(store, refs).await,
        };
        if refs.iter().any(|(name, _)| !index.contains_ref(name)) {
            return Err(corrupt_path(
                "checkpoint visibility",
                "captured initial ref is absent",
            ));
        }
        let whole = refs.iter().filter(|(_, without)| without.is_empty());
        let mut objects = index.objects_for_refs(whole.map(|(name, _)| *name));
        for (name, without) in refs.iter().filter(|(_, without)| !without.is_empty()) {
            let listed = index.objects_for_refs([*name]).into_iter();
            objects.extend(listed.filter(|oid| !without.contains(oid)));
        }
        Ok(objects)
    }

    /// Tell which objects any of some refs' closures holds. Each name comes with objects
    /// that do not count as its own, and each object with its ordinal.
    async fn contains_in_any(
        &self,
        store: &Store,
        refs: Vec<(&str, Removed)>,
        objects: &[([u8; 20], u32)],
    ) -> Result<Vec<bool>> {
        let index = match self {
            Self::Complete(index) => index,
            Self::Paged(reader) => return reader.contains_in_refs(store, refs, objects).await,
        };
        let is_held = |(oid, _): &([u8; 20], u32)| {
            let mut refs = refs.iter().filter(|(_, without)| !without.contains(oid));
            refs.any(|(name, _)| index.contains_in_ref(name, oid))
        };
        Ok(objects.iter().map(is_held).collect())
    }
}

/// Retain immutable prior ref closures while applying authenticated visibility edits.
///
/// Copies share every applied layer, so a later capture can extend an earlier one.
#[derive(Clone)]
pub struct CapturedVisibility {
    store: Store,
    initial: Initial,
    /// The checkpoint's recorded steps, which `initial` drops when it is loaded.
    history: Option<Arc<LayeredVisibilityReader>>,
    layers: SharedList<Arc<Layer>>,
    refs: BTreeMap<String, usize>,
    /// The layers that added or removed each object, newest first: every loaded
    /// change, and each layer's tip as added.
    ///
    /// A walk asks about every object that it meets, and thousands of pushes can lie
    /// between a closure and its checkpoint. No question can look into each of them.
    changes: SharedRows<GitVisibilityOid, (u32, bool)>,
    /// Changed objects that the layers hold in memory.
    loaded: u64,
    /// How many layers can add objects that neither `changes` nor the checkpoint names.
    paged: usize,
    /// The refs of which this copy recalled older tips. `None` means that no more are
    /// left.
    recalled: BTreeMap<String, Option<Recalled>>,
}

/// How far one ref's recorded steps lead back so far.
#[derive(Clone, Copy)]
struct Recalled {
    steps: u32,
    oldest: usize,
}

impl CapturedVisibility {
    /// Open a capture of a repository without refs.
    pub fn empty(store: Store) -> Result<Self> {
        let none = "0".repeat(64);
        let index = GitVisibilityIndex::new(0, none.clone(), none, BTreeMap::new())?;
        Self::new(store, index, &BTreeMap::new())
    }

    /// Seed captured closures from complete authenticated visibility evidence.
    ///
    /// `tips` names the refs as `initial` describes them.
    pub fn new(
        store: Store,
        initial: GitVisibilityIndex,
        tips: &BTreeMap<String, String>,
    ) -> Result<Self> {
        let counts = tips.keys().map(|name| initial.object_count(name));
        let counts = counts.collect();
        let initial = Initial::Complete(Arc::new(initial));
        Self::seed(store, initial, None, tips, counts)
    }

    /// Seed captured closures from the checkpoint's authenticated visibility pages.
    ///
    /// `tips` names the refs as the checkpoint describes them.
    pub async fn from_checkpoint(
        store: Store,
        reader: Arc<LayeredVisibilityReader>,
        tips: &BTreeMap<String, String>,
    ) -> Result<Self> {
        let names = tips.keys().map(String::as_str).collect::<Vec<_>>();
        let counts = reader.object_counts(&store, &names).await?;
        let initial = Initial::Paged(Arc::clone(&reader));
        Self::seed(store, initial, Some(reader), tips, counts)
    }

    /// Copy this capture for a reader whose `store` has everything that it names.
    ///
    /// Later controls can name leaves that only the reader's store shows.
    #[must_use]
    pub fn for_store(&self, store: Store) -> Self {
        Self {
            store,
            ..self.clone()
        }
    }

    /// Forget the steps that the checkpoint recorded, so that no older tip is known.
    ///
    /// Use this for a root of the tagged format. Its steps can repeat objects that the
    /// ref already had, and an older closure derived from them would lack these.
    #[must_use]
    pub fn without_history(mut self) -> Self {
        self.history = None;
        self
    }

    fn seed(
        store: Store,
        initial: Initial,
        history: Option<Arc<LayeredVisibilityReader>>,
        tips: &BTreeMap<String, String>,
        counts: Vec<Option<u64>>,
    ) -> Result<Self> {
        let mut captured = Self {
            store,
            initial,
            history,
            layers: SharedList::default(),
            refs: BTreeMap::new(),
            changes: SharedRows::default(),
            loaded: 0,
            paged: 0,
            recalled: BTreeMap::new(),
        };
        let mut rows = Vec::with_capacity(tips.len());
        for ((name, tip), count) in tips.iter().zip(counts) {
            if let Some(count) = count {
                let tip = decode_oid(tip)?;
                let evidence = Evidence::Initial {
                    name: name.clone(),
                    count,
                };
                let layer = captured.add(tip, None, evidence, &mut rows)?;
                captured.refs.insert(name.clone(), layer);
            }
        }
        captured.changes.add(rows);
        Ok(captured)
    }

    /// Know one more closure. Its parent must already be known, and `rows` must join
    /// `changes` before the next question.
    fn add(
        &mut self,
        tip: [u8; 20],
        parent: Option<usize>,
        evidence: Evidence,
        rows: &mut Vec<(GitVisibilityOid, (u32, bool))>,
    ) -> Result<usize> {
        let index = self.layers.len();
        let number = u32::try_from(index)
            .map_err(|_| corrupt_path("captured visibility", "closure count overflows"))?;
        rows.push((tip, (number, true)));
        let mut layer = Layer {
            tip,
            parent,
            depth: 0,
            total: evidence.size(),
            jump: index,
            unindexed: None,
            evidence,
        };
        if let Some(base) = layer.base() {
            let below = self.layer(base)?;
            let first = self.layer(below.jump)?;
            let second = self.layer(first.jump)?;
            // Two equal jumps in a row make a longer one.
            let is_equal = below.depth - first.depth == first.depth - second.depth;
            layer.jump = if is_equal { first.jump } else { base };
            layer.depth = below.depth + 1;
            layer.total += below.total;
            layer.unindexed = below.unindexed;
        }
        if let Evidence::Loaded { changes, .. } = &layer.evidence {
            let added = changes.added.iter().filter(|oid| **oid != tip);
            rows.extend(added.map(|oid| (*oid, (number, true))));
            rows.extend(changes.removed.iter().map(|oid| (*oid, (number, false))));
        } else {
            layer.unindexed = Some(index);
        }
        self.paged += usize::from(matches!(layer.evidence, Evidence::Paged { .. }));
        self.layers.push(Arc::new(layer));
        Ok(index)
    }

    /// [`Self::add`] a single closure.
    fn push(&mut self, tip: [u8; 20], parent: Option<usize>, evidence: Evidence) -> Result<usize> {
        let mut rows = Vec::new();
        let layer = self.add(tip, parent, evidence, &mut rows)?;
        self.changes.add(rows);
        Ok(layer)
    }

    /// Know the closure of `tip`, which a push that is being planned brings.
    ///
    /// It holds what `base` does, plus `added` and minus `removed`. Without a base,
    /// `added` is all of it. Both lists are exact, sorted and disjoint. No ref
    /// points at the tip yet, so only a private copy should plan it.
    pub fn plan(
        &mut self,
        tip: GitVisibilityOid,
        base: Option<Closure>,
        added: Vec<GitVisibilityOid>,
        removed: Vec<GitVisibilityOid>,
    ) -> Result<Closure> {
        let evidence = Evidence::Loaded {
            changes: Changes { added, removed },
            replaces: base.is_none(),
        };
        self.push(tip, base.map(|base| base.0), evidence)
            .map(Closure)
    }

    /// The current closure of `name`.
    #[must_use]
    pub fn closure(&self, name: &str) -> Option<Closure> {
        self.refs.get(name).copied().map(Closure)
    }

    /// The exact closure of `tip` if any ref points at it or did, as far as this
    /// capture knows.
    ///
    /// A tip that merely lies in a closure does not count: the rest of that
    /// closure is not reachable from it. Layers stay after their refs move on or
    /// disappear, because a capture can order such a change before its borrower.
    #[must_use]
    pub fn closure_of(&self, tip: &GitVisibilityOid) -> Option<Closure> {
        let mut layers = self.changes.of(tip).map(|(layer, _)| *layer as usize);
        let is_tip = |layer: &usize| {
            self.layers
                .get(*layer)
                .is_some_and(|layer| layer.tip == *tip)
        };
        layers.find(is_tip).map(Closure)
    }

    /// Estimate without a read how many objects `closure` holds. This is exact for one
    /// that a checkpoint captured, and each recorded change counts as one more object.
    #[must_use]
    pub fn size_hint(&self, closure: Closure) -> u64 {
        self.layers.get(closure.0).map_or(0, |layer| layer.total)
    }

    /// Count the current refs.
    #[must_use]
    pub fn ref_count(&self) -> usize {
        self.refs.len()
    }

    /// Drop the refs that `keep` does not accept. Their closures stay known by tip.
    pub fn retain_refs(&mut self, keep: impl Fn(&str) -> bool) {
        self.refs.retain(|name, _| keep(name));
    }

    /// Tell whether `closure` holds `oid`, or `None` if only a read can tell.
    #[must_use]
    pub fn recollect(&self, closure: Closure, oid: &[u8; 20]) -> Option<bool> {
        let mut next = Some(closure.0);
        while let Some(index) = next {
            let layer = self.layers.get(index)?;
            next = layer.next(index);
            if layer.unindexed != Some(index) {
                match self.changed(index, layer.unindexed, oid) {
                    None => continue,
                    change => return change,
                }
            }
            // No newer change removed this tip, or it would have decided.
            if layer.tip == *oid {
                return Some(true);
            }
            let changes = match &layer.evidence {
                Evidence::Loaded { changes, .. } => changes,
                Evidence::Recalled { changes, .. } => changes.get()?,
                Evidence::Paged { .. } => return None,
                Evidence::Initial { name, .. } => {
                    return match &self.initial {
                        Initial::Complete(index) => Some(index.contains_in_ref(name, oid)),
                        Initial::Paged(_) => None,
                    };
                }
            };
            if let Some(change) = changes.get(oid) {
                return Some(change == VisibilityChange::Added);
            }
        }
        // The changes alone make up the whole closure.
        Some(false)
    }

    /// The ref whose checkpoint closure the recorded changes of `closure` start from.
    #[must_use]
    pub fn origin(&self, closure: Closure) -> Option<&str> {
        let mut next = Some(closure.0);
        while let Some(index) = next {
            let layer = self.layers.get(index)?;
            if let Evidence::Initial { name, .. } = &layer.evidence {
                return Some(name);
            }
            next = layer.next(index);
        }
        None
    }

    /// Hold the checkpoint's closures in memory for an operation with many questions.
    ///
    /// One read of the whole section is cheaper than the pages of many closures.
    /// Other copies stay paged, so drop this one with its operation.
    pub async fn load_checkpoint(&mut self) -> Result<()> {
        if let Initial::Paged(reader) = &self.initial {
            let complete = reader.index(&self.store).await?;
            self.initial = Initial::Complete(complete);
        }
        Ok(())
    }

    /// Whether an earlier [`Self::recall`] learned all that there is of `name`.
    #[must_use]
    pub fn is_recalled(&self, name: &str) -> bool {
        self.history.is_none() || self.recalled.get(name).is_some_and(Option::is_none)
    }

    /// Learn older tips of `name` from the steps that the checkpoint recorded.
    ///
    /// Steps end where the ref did not simply grow. Returns whether new tips are
    /// known now. Only a private copy should recall them.
    pub async fn recall(&mut self, name: &str) -> Result<bool> {
        let Some(reader) = self.history.clone() else {
            return Ok(false);
        };
        let recalled = match self.recalled.get(name) {
            Some(recalled) => *recalled,
            None => {
                let mut layers = self.layers.iter();
                let is_initial = |layer: &Arc<Layer>| matches!(&layer.evidence, Evidence::Initial { name: initial, .. } if initial == name);
                let oldest = layers.position(is_initial);
                oldest.map(|oldest| Recalled { steps: 0, oldest })
            }
        };
        let Some(recalled) = recalled else {
            self.recalled.insert(name.to_owned(), None);
            return Ok(false);
        };
        let room = MAX_RECALLED_STEPS - recalled.steps;
        let limit = recalled.steps.max(RECALLED_STEPS).min(room);
        let steps = reader
            .recorded_steps(&self.store, name, recalled.steps, limit)
            .await?;
        let mut next = Recalled {
            steps: recalled.steps + limit,
            ..recalled
        };
        let mut is_complete = next.steps == MAX_RECALLED_STEPS || steps.len() < limit as usize;
        for step in steps {
            if step.to != self.layer(next.oldest)?.tip {
                is_complete = true;
                break;
            }
            let tip = step.from;
            let evidence = Evidence::Recalled {
                reader: Arc::clone(&reader),
                step: Box::new(step),
                changes: OnceCell::new(),
            };
            next.oldest = self.push(tip, Some(next.oldest), evidence)?;
        }
        let left = (!is_complete).then_some(next);
        self.recalled.insert(name.to_owned(), left);
        Ok(next.oldest != recalled.oldest)
    }

    /// Rule out objects that no known closure holds, in requested order.
    ///
    /// This asks none of the closures, so `true` proves nothing.
    pub async fn may_hold(&self, oids: &[[u8; 20]]) -> Result<Vec<bool>> {
        admit_query(oids)?;
        let mut search = self.start(oids);
        self.rule_out(&mut search).await?;
        let mut may_hold = vec![false; oids.len()];
        for object in search.pending {
            may_hold[object.position] = true;
        }
        Ok(may_hold)
    }

    /// Check batched object membership in one known closure, in requested order.
    pub async fn contains_in(&self, closure: Closure, oids: &[[u8; 20]]) -> Result<Vec<bool>> {
        self.contains_in_any(&[closure], oids).await
    }

    /// Tell which objects any of some known closures holds, in requested order.
    ///
    /// Their reads take place together, so many closures cost little more time than one.
    pub async fn contains_in_any(
        &self,
        closures: &[Closure],
        oids: &[[u8; 20]],
    ) -> Result<Vec<bool>> {
        admit_query(oids)?;
        self.contains(Open::closures(closures), oids).await
    }

    /// Find the one of `others` that the fewest recorded changes separate from
    /// `closure`, or `None` if they connect none of them.
    #[must_use]
    pub fn nearest(&self, closure: Closure, others: &[Closure]) -> Option<Closure> {
        let near = others.iter().filter_map(|other| {
            let distance = self.distance(closure.0, other.0)?;
            Some((distance, *other))
        });
        near.min_by_key(|(distance, _)| *distance)
            .map(|(_, other)| other)
    }

    /// Find the ref whose current closure the fewest recorded changes separate
    /// from `closure`. Of equally near ones, prefer `likely` refs.
    #[must_use]
    pub fn nearest_ref(&self, closure: Closure, likely: &[&str]) -> Option<(&str, Closure)> {
        let refs = self.refs.iter().filter_map(|(name, layer)| {
            let distance = self.distance(closure.0, *layer)?;
            Some((
                distance,
                !likely.contains(&name.as_str()),
                name.as_str(),
                *layer,
            ))
        });
        let (_, _, name, layer) = refs.min()?;
        Some((name, Closure(layer)))
    }

    /// Count the changed objects between two layers, or return `None` if no recorded
    /// changes connect them.
    fn distance(&self, left: usize, right: usize) -> Option<u64> {
        let layer = |index: usize| self.layers.get(index);
        let total = layer(left)?.total + layer(right)?.total;
        let (mut left, mut right) = (left, right);
        while left != right {
            let (above, below) = (layer(left)?, layer(right)?);
            if above.depth < below.depth {
                std::mem::swap(&mut left, &mut right);
            } else if above.depth > below.depth {
                let is_near = layer(above.jump)?.depth >= below.depth;
                left = if is_near { above.jump } else { above.base()? };
            } else if above.depth > 0 && above.jump != below.jump {
                // Equal depths have equal jumps, so both stay above what they share.
                (left, right) = (above.jump, below.jump);
            } else {
                (left, right) = (above.base()?, below.base()?);
            }
        }
        Some(total - 2 * layer(left)?.total)
    }

    /// List what `want` holds and `have` lacks, as recorded changes tell it.
    ///
    /// Every such object is listed, in ascending order. An object that both hold
    /// can be listed too, if a change added it once more. `None` means that no
    /// recorded changes connect the closures, or more than `limit` do.
    pub async fn missing(
        &self,
        want: Closure,
        have: Closure,
        limit: u64,
    ) -> Result<Option<Vec<[u8; 20]>>> {
        let mut wanted = Side::new(want);
        let mut held = Side::new(have);
        let mut left = limit;
        let common = loop {
            let side = match (wanted.next, held.next) {
                (None, _) => break None,
                (Some(want), Some(have)) if self.layer(want)?.tip == self.layer(have)?.tip => {
                    break Some(want);
                }
                // Every closure comes after the one that it differs from.
                (Some(want), Some(have)) if have > want => &mut held,
                (Some(want), _) => {
                    if matches!(self.layer(want)?.evidence, Evidence::Initial { .. }) {
                        return Ok(None);
                    }
                    &mut wanted
                }
            };
            let Some(rest) = side.follow(self, left).await? else {
                return Ok(None);
            };
            left = rest;
        };
        let Some(common) = common else {
            // The recorded changes alone make up the whole wanted closure.
            let objects = wanted.changes.iter().filter(|(_, change)| change.last);
            let objects = objects.map(|(oid, _)| *oid).collect::<Vec<_>>();
            let present = self.contains(Open::new([have.0]), &objects).await?;
            let missing = objects.into_iter().zip(present);
            return Ok(Some(
                missing
                    .filter_map(|(oid, present)| (!present).then_some(oid))
                    .collect(),
            ));
        };
        let mut missing = Vec::new();
        for (oid, change) in &wanted.changes {
            let is_held = match held.changes.get(oid) {
                Some(change) => change.last,
                // Only a closure that holds an object can lose it.
                None => !change.first,
            };
            if change.last && !is_held {
                missing.push(*oid);
            }
        }
        let mut unsure = Vec::new();
        for (oid, change) in &held.changes {
            if change.last || wanted.changes.contains_key(oid) {
                continue;
            }
            // The common closure held what a change removed first. What one
            // added first, it held only if that change repeated it.
            if change.first {
                unsure.push(*oid);
            } else {
                missing.push(*oid);
            }
        }
        let present = self.contains(Open::new([common]), &unsure).await?;
        let present = unsure.into_iter().zip(present);
        missing.extend(present.filter_map(|(oid, present)| present.then_some(oid)));
        missing.sort_unstable();
        Ok(Some(missing))
    }

    fn layer(&self, index: usize) -> Result<&Layer> {
        self.layers
            .get(index)
            .map(AsRef::as_ref)
            .ok_or_else(|| corrupt_path("capsule Git visibility", "closure parent is invalid"))
    }

    /// Tell which objects any of some closures holds.
    async fn contains(&self, closures: Open, oids: &[[u8; 20]]) -> Result<Vec<bool>> {
        let mut search = self.start(oids);
        let initial = self.walk(closures, &mut search).await?;
        self.ask(initial, &mut search).await?;
        Ok(search.found)
    }

    fn start(&self, oids: &[[u8; 20]]) -> Search {
        let pending = oids.iter().enumerate();
        let pending = pending.map(|(position, oid)| Pending {
            position,
            oid: *oid,
            is_changed: self.changes.of(oid).next().is_some(),
            ordinal: None,
        });
        let mut pending = pending.collect::<Vec<_>>();
        pending.sort_by_key(|object| !object.is_changed);
        Search {
            found: vec![false; oids.len()],
            pending,
            is_looked_up: false,
        }
    }

    /// Follow the changes that make up some closures down to the checkpoint. Return the
    /// refs whose checkpoint closures they start from, each with what does not count there.
    async fn walk(&self, mut open: Open, search: &mut Search) -> Result<Vec<(&str, Removed)>> {
        let mut initial = Vec::new();
        while !search.pending.is_empty()
            && let Some((index, mut removed)) = open.pop()
        {
            let layer = self.layer(index)?;
            if let Evidence::Initial { name, .. } = &layer.evidence {
                initial.push((name.as_str(), removed));
                continue;
            }
            let is_indexed = layer.unindexed != Some(index);
            let asked = search.pending.iter();
            // `changes` tells about most layers, and only about the objects at the front.
            let asked = asked.take_while(|object| object.is_changed || !is_indexed);
            let asked = asked.filter(|object| !removed.contains(&object.oid));
            let asked = asked.map(|object| (object.position, object.oid));
            let (positions, oids): (Vec<_>, Vec<_>) = asked.unzip();
            let answers = if is_indexed {
                let changed = |oid| self.changed(index, layer.unindexed, oid);
                oids.iter().map(changed).collect()
            } else {
                layer.evidence.lookup(&self.store, &oids).await?
            };
            let is_any_found = answers.contains(&Some(true));
            for ((position, oid), is_added) in positions.into_iter().zip(oids).zip(answers) {
                match is_added {
                    Some(true) => search.found[position] = true,
                    Some(false) => {
                        removed.insert(oid);
                    }
                    None => {}
                }
            }
            if is_any_found {
                search.drop_found();
            }
            if let Some(next) = layer.next(index) {
                open.add(next, removed);
            }
        }
        Ok(initial)
    }

    /// Ask the checkpoint closures of some refs about the objects that no change told about.
    async fn ask(&self, mut refs: Vec<(&str, Removed)>, search: &mut Search) -> Result<()> {
        if refs.is_empty() || search.pending.is_empty() {
            return Ok(());
        }
        self.rule_out(search).await?;
        let asked = search.pending.iter();
        let asked = asked.filter_map(|object| {
            let ordinal = object.ordinal?;
            Some((object.position, (object.oid, ordinal)))
        });
        let (positions, objects): (Vec<_>, Vec<_>) = asked.unzip();
        refs.retain(|(_, without)| objects.iter().any(|(oid, _)| !without.contains(oid)));
        if refs.is_empty() {
            return Ok(());
        }
        let held = self.initial.contains_in_any(&self.store, refs, &objects);
        for (position, is_held) in positions.into_iter().zip(held.await?) {
            search.found[position] = is_held;
        }
        search.drop_found();
        Ok(())
    }

    /// Give up on the objects that no known closure can hold.
    ///
    /// Most asked objects are new. One read of the dictionary shows that no checkpoint
    /// closure holds them, and the recorded changes show that no later one does.
    async fn rule_out(&self, search: &mut Search) -> Result<()> {
        if search.is_looked_up {
            return Ok(());
        }
        let oids = search.pending.iter().map(|object| object.oid);
        let oids = oids.collect::<Vec<_>>();
        let ordinals = self.initial.ordinals(&self.store, &oids).await?;
        for (object, ordinal) in search.pending.iter_mut().zip(ordinals) {
            object.ordinal = ordinal;
        }
        search.is_looked_up = true;
        search
            .pending
            .retain(|object| object.ordinal.is_some() || object.is_changed || self.paged > 0);
        Ok(())
    }

    /// Tell whether the newest of the closure's changes to `oid` added it.
    ///
    /// Only changes after the layer `below` count. That one has to be asked first.
    fn changed(&self, closure: usize, below: Option<usize>, oid: &[u8; 20]) -> Option<bool> {
        let changes = self.changes.of(oid);
        let changes = changes.map(|(layer, present)| (*layer as usize, *present));
        let mut changes = changes.take_while(|(layer, _)| Some(*layer) > below);
        let (_, present) = changes.find(|(layer, _)| self.builds_on(closure, *layer))?;
        Some(present)
    }

    /// Whether the closure `index` is `older` or differs from it by recorded changes.
    fn builds_on(&self, mut index: usize, older: usize) -> bool {
        // Every closure comes after the ones that it builds on.
        while index > older {
            let Some(layer) = self.layers.get(index) else {
                return false;
            };
            let Some(base) = layer.base() else {
                return false;
            };
            index = if layer.jump >= older {
                layer.jump
            } else {
                base
            };
        }
        index == older
    }

    /// Tell which objects any current ref holds, asking the `likely` refs first and
    /// then the ones that changed last.
    ///
    /// An object that no ref holds can take the pages of every checkpoint closure. Give up
    /// after `closures` of them, and leave such an object undecided as `None`.
    pub async fn find(
        &self,
        oids: &[[u8; 20]],
        likely: &[&str],
        closures: usize,
    ) -> Result<Vec<Option<bool>>> {
        admit_query(oids)?;
        let mut search = self.start(oids);
        let likely = likely.iter().filter_map(|name| self.refs.get(*name));
        let likely = likely.copied().collect::<BTreeSet<_>>();
        let first = Open::new(likely.iter().copied());
        let refs = self.walk(first, &mut search).await?;
        let closures = closures.saturating_sub(refs.len());
        self.ask(refs, &mut search).await?;

        let others = self.refs.values().copied();
        let others = Open::new(others.filter(|layer| !likely.contains(layer)));
        let mut refs = self.walk(others, &mut search).await?;
        // Every change adds a layer behind the checkpoint's own.
        refs.sort_by_key(|(name, _)| Reverse(self.refs.get(*name)));
        let is_cut = refs.len() > closures;
        refs.truncate(closures);
        let mut count = ASKED_CLOSURES;
        while !refs.is_empty() && !search.pending.is_empty() {
            let rest = refs.split_off(count.min(refs.len()));
            self.ask(refs, &mut search).await?;
            refs = rest;
            count *= 8;
        }
        let answers = search.found.iter().copied();
        let mut answers = answers.map(Some).collect::<Vec<_>>();
        if is_cut {
            self.rule_out(&mut search).await?;
            for object in search.pending {
                if object.ordinal.is_some() {
                    answers[object.position] = None;
                }
            }
        }
        Ok(answers)
    }

    /// List what some known closures hold together, in ascending order. This reads
    /// whole sets, but each only once.
    pub async fn objects_in(&self, closures: &[Closure]) -> Result<Vec<[u8; 20]>> {
        let mut open = Open::closures(closures);
        let mut initial = Vec::new();
        let mut objects = Vec::new();
        while let Some((index, mut removed)) = open.pop() {
            let layer = self.layer(index)?;
            if let Evidence::Initial { name, .. } = &layer.evidence {
                initial.push((name.as_str(), removed));
                continue;
            }
            let changes = layer.evidence.changes(&self.store).await?;
            let changes = changes.ok_or_else(|| {
                MetadataError::Internal("a closure layer has no changes".to_owned())
            })?;
            let added = changes.added.iter();
            objects.extend(added.filter(|oid| !removed.contains(*oid)));
            if let Some(base) = layer.base() {
                removed.extend(changes.removed.iter().copied());
                open.add(base, removed);
            }
        }
        objects.extend(self.initial.objects(&self.store, initial).await?);
        // The checkpoint's objects mostly are in order already.
        objects.sort();
        objects.dedup();
        Ok(objects)
    }

    /// Order the edits of one transaction, see [`evidence_order`].
    fn order(&self, headers: &[Option<VisibilityEditHeader>]) -> Result<Option<Vec<usize>>> {
        let links = headers.iter().map(|header| {
            let new = header.as_ref().map(VisibilityEditHeader::new_oid);
            let borrowed = header
                .as_ref()
                .and_then(VisibilityEditHeader::borrowed_base);
            EvidenceLink::new(new, borrowed, |tip| self.closure_of(tip).is_some())
        });
        Ok(evidence_order(&links.collect::<Result<Vec<_>>>()?))
    }

    /// Check expected ref values and captured prior-closure availability.
    pub async fn ready(
        &self,
        control: &CapsuleControl,
        refs: &BTreeMap<String, String>,
    ) -> Result<bool> {
        if control
            .transaction()
            .edits()
            .iter()
            .any(|edit| refs.get(edit.ref_name()).map(String::as_str) != edit.expected_old())
        {
            return Ok(false);
        }
        let Some((_, headers)) = control.paged_visibility_headers(&self.store).await? else {
            return Ok(true);
        };
        let edits = control.transaction().edits();
        let mut live = edits
            .iter()
            .zip(&headers)
            .filter(|(_, header)| header.is_some());
        if live.any(|(edit, _)| {
            edit.expected_old().is_some() && !self.refs.contains_key(edit.ref_name())
        }) {
            return Ok(false);
        }
        Ok(self.order(&headers)?.is_some())
    }

    /// Apply one authenticated control without widening to mutable ref state.
    pub async fn apply(&mut self, control: &CapsuleControl) -> Result<()> {
        let Some((retained, headers)) = control.paged_visibility_headers(&self.store).await? else {
            // No payload skips OID changes, not deletion of an entire ref.
            // Prior layers still anchor already captured descendant closures.
            for edit in control.transaction().edits() {
                if edit.new_oid().is_none() {
                    self.refs.remove(edit.ref_name());
                }
            }
            return Ok(());
        };
        let reader = retained.tip_scan();
        let edits = control.transaction().edits();
        let order = self.order(&headers)?.ok_or_else(|| {
            corrupt_path(
                "capsule Git visibility",
                "visibility edit borrows a closure that nothing supplies",
            )
        })?;
        let headers = headers
            .into_iter()
            .map(|header| header.map(Arc::new))
            .collect::<Vec<_>>();
        // A tip's own edit evidence does not depend on earlier closure layers.
        // Serial reads cost one storage round trip per page per ref, so read
        // later tips ahead. Consumption keeps this order: closure checks and
        // their errors keep sequential precedence. The first read runs alone to
        // warm the pages every tip shares.
        let store = self.store.clone();
        let mut reads = order
            .iter()
            .map(|index| &headers[*index])
            .map(|header| {
                let load = header.as_ref().is_some_and(|header| {
                    let count = u64::from(header.added_count()) + u64::from(header.removed_count());
                    let limit = if header.replaces() {
                        LOADED_CLOSURE
                    } else {
                        LOADED_EDIT
                    };
                    let load = count <= limit && self.loaded + count <= LOADED_OBJECTS;
                    self.loaded += if load { count } else { 0 };
                    load
                });
                (header.clone(), load)
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|(header, load)| {
                // Owned inputs keep the stream Send for spawned callers.
                let (reader, store) = (Arc::clone(&reader), store.clone());
                async move {
                    let Some(header) = header else {
                        return Ok(None);
                    };
                    let tip = decode_oid(header.new_oid())?;
                    if load {
                        let changes = Changes::load(&reader, &store, &header).await?;
                        return Ok(Some((tip, changes.get(&tip), Some(changes))));
                    }
                    let change = reader
                        .lookup(&store, header.name(), &[tip])
                        .await?
                        .ok_or_else(|| {
                            corrupt_path("capsule Git visibility", "required edit is absent")
                        })?;
                    Ok::<_, MetadataError>(Some((tip, change[0], None)))
                }
            });
        let tips = futures_util::stream::iter(reads.next())
            .then(|read| read)
            .chain(futures_util::stream::iter(reads).buffered(TIP_READS));
        let mut tips = std::pin::pin!(tips);
        for index in order {
            let (edit, header) = (&edits[index], headers[index].clone());
            let tip = tips.next().await;
            let Some(header) = header else {
                self.refs.remove(edit.ref_name());
                continue;
            };
            let parent = match header.borrowed_base() {
                Some(tip) => self.closure_of(&decode_oid(tip)?).map(|closure| closure.0),
                None => self.refs.get(edit.ref_name()).copied(),
            };
            if let Some(old) = header.old_oid()
                && !self
                    .contains(Open::new(parent), &[decode_oid(old)?])
                    .await?[0]
            {
                return Err(corrupt_path(
                    "capsule Git visibility",
                    "visibility delta prior closure does not contain its old ref tip",
                ));
            }
            let (new, change, changes) = tip.transpose()?.flatten().ok_or_else(|| {
                MetadataError::Internal("captured tip read is missing".to_owned())
            })?;
            let visible = match change {
                Some(VisibilityChange::Added) => true,
                Some(VisibilityChange::Removed) => false,
                None if !header.replaces() => self.contains(Open::new(parent), &[new]).await?[0],
                None => false,
            };
            if !visible {
                return Err(corrupt_path(
                    "capsule Git visibility",
                    "visibility edit result does not contain its new ref tip",
                ));
            }
            let paged;
            let removed = match &changes {
                Some(changes) => &changes.removed,
                None => {
                    paged = reader
                        .changed(&self.store, &header, VisibilityChange::Removed)
                        .await?;
                    if !paged.is_empty() {
                        // This lookup rejects an object that is in both sets.
                        reader
                            .lookup(&self.store, edit.ref_name(), &paged)
                            .await?
                            .ok_or_else(|| {
                                corrupt_path("capsule Git visibility", "required edit is absent")
                            })?;
                    }
                    &paged
                }
            };
            let held = self.contains(Open::new(parent), removed).await?;
            if held.contains(&false) {
                return Err(corrupt_path(
                    "capsule Git visibility",
                    "visibility edit removes an object outside the prior closure",
                ));
            }
            // Captured layers own point membership, not a materialized global
            // dictionary. Complete GitVisibilityIndex construction enforces its
            // distinct-object limit; scanning additions here multiplies history I/O.
            let evidence = match changes {
                Some(changes) => Evidence::Loaded {
                    changes,
                    replaces: header.replaces(),
                },
                None => Evidence::Paged {
                    reader: retained.clone(),
                    header,
                },
            };
            let layer = self.push(new, parent, evidence)?;
            self.refs.insert(edit.ref_name().to_owned(), layer);
        }
        Ok(())
    }
}

/// The changes between one closure and an older one.
struct Side {
    /// Where the changes led so far, or `None` once they make up a whole closure.
    next: Option<usize>,
    changes: BTreeMap<[u8; 20], Membership>,
}

/// Whether the oldest and the newest change of an object added it.
struct Membership {
    first: bool,
    last: bool,
}

impl Side {
    fn new(closure: Closure) -> Self {
        Self {
            next: Some(closure.0),
            changes: BTreeMap::new(),
        }
    }

    /// Follow one closure to the one that it differs from. Returns what then is
    /// left of `limit` changes, or `None` if that is too few.
    async fn follow(&mut self, captured: &CapturedVisibility, limit: u64) -> Result<Option<u64>> {
        let Some(index) = self.next else {
            return Ok(Some(limit));
        };
        let layer = captured.layer(index)?;
        let Some(left) = limit.checked_sub(layer.evidence.size()) else {
            return Ok(None);
        };
        self.next = layer.base();
        if let Some(changes) = layer.evidence.changes(&captured.store).await? {
            for (oids, added) in [(&changes.added, true), (&changes.removed, false)] {
                for oid in oids {
                    let last = Membership {
                        first: added,
                        last: added,
                    };
                    self.changes.entry(*oid).or_insert(last).first = added;
                }
            }
        }
        Ok(Some(left))
    }
}

/// Closure layers that a walk still has to visit.
///
/// Each comes with the objects that do not count there, because every way to it passes a
/// newer layer that removed them.
struct Open(BTreeMap<usize, Removed>);

impl Open {
    fn new(layers: impl IntoIterator<Item = usize>) -> Self {
        let layers = layers.into_iter();
        Self(layers.map(|layer| (layer, Removed::new())).collect())
    }

    fn closures(closures: &[Closure]) -> Self {
        Self::new(closures.iter().map(|closure| closure.0))
    }

    /// Take the last layer. A closure comes after the ones that it builds on, so this one
    /// has met all that lead to it.
    fn pop(&mut self) -> Option<(usize, Removed)> {
        self.0.pop_last()
    }

    fn add(&mut self, layer: usize, mut removed: Removed) {
        match self.0.entry(layer) {
            Entry::Vacant(entry) => {
                entry.insert(removed);
            }
            Entry::Occupied(mut entry) => {
                let others = entry.get_mut();
                if removed.len() < others.len() {
                    std::mem::swap(others, &mut removed);
                }
                others.retain(|oid| removed.contains(oid));
            }
        }
    }
}

/// Progress of one question over several closures.
struct Search {
    /// Whether an asked closure holds each object.
    found: Vec<bool>,
    /// The objects that none holds so far. Those that [`CapturedVisibility::changes`]
    /// names come first.
    pending: Vec<Pending>,
    /// Whether the checkpoint's dictionary was asked about `pending`.
    is_looked_up: bool,
}

struct Pending {
    /// Its place in the question.
    position: usize,
    oid: GitVisibilityOid,
    is_changed: bool,
    /// What the checkpoint's dictionary told, if it has the object.
    ordinal: Option<u32>,
}

impl Search {
    fn drop_found(&mut self) {
        let found = &self.found;
        self.pending.retain(|object| !found[object.position]);
    }
}

/// What one edit of a transaction supplies to the others and needs from them.
struct EvidenceLink {
    new: Option<GitVisibilityOid>,
    /// Tip of the borrowed closure, if no earlier transaction supplied it.
    needed: Option<GitVisibilityOid>,
}

impl EvidenceLink {
    fn new(
        new: Option<&str>,
        borrowed: Option<&str>,
        is_known: impl Fn(&GitVisibilityOid) -> bool,
    ) -> Result<Self> {
        let borrowed = borrowed.map(decode_oid).transpose()?;
        Ok(Self {
            new: new.map(decode_oid).transpose()?,
            needed: borrowed.filter(|tip| !is_known(tip)),
        })
    }
}

/// Order the edits of one transaction so that each closure comes before the ones
/// that evidence derives from it.
///
/// The refs of a transaction move together, so one can borrow the new closure of
/// another one. Returns `None` if nothing supplies a needed closure.
fn evidence_order(links: &[EvidenceLink]) -> Option<Vec<usize>> {
    let mut order = Vec::with_capacity(links.len());
    let mut waiting = HashMap::<_, Vec<_>>::new();
    for (index, link) in links.iter().enumerate() {
        match link.needed {
            Some(tip) => waiting.entry(tip).or_default().push(index),
            None => order.push(index),
        }
    }
    let mut next = 0;
    while let Some(&index) = order.get(next) {
        next += 1;
        let followers = links[index].new.and_then(|tip| waiting.remove(&tip));
        order.extend(followers.into_iter().flatten());
    }
    waiting.is_empty().then_some(order)
}

/// Order the edits of one transaction over a complete index, see [`evidence_order`].
fn index_order(
    transaction: &CapsuleTransaction,
    delta: Option<&CapsuleVisibilityDelta>,
    index: &GitVisibilityIndex,
) -> Result<Option<Vec<usize>>> {
    let evidence = delta.map(CapsuleVisibilityDelta::edits);
    let links = transaction.edits().iter().map(|edit| {
        let evidence = evidence.and_then(|rows| rows.get(edit.ref_name()));
        let borrowed = evidence.and_then(GitVisibilityEdit::borrowed_base);
        EvidenceLink::new(edit.new_oid(), borrowed, |tip| index.has_base(tip))
    });
    Ok(evidence_order(&links.collect::<Result<Vec<_>>>()?))
}

/// List the tips whose closures the evidence of one transaction borrows.
pub fn borrowed_tips(delta: Option<&CapsuleVisibilityDelta>) -> Result<Vec<GitVisibilityOid>> {
    let edits = delta.into_iter().flat_map(|delta| delta.edits().values());
    let bases = edits.filter_map(GitVisibilityEdit::borrowed_base);
    bases.map(decode_oid).collect()
}

/// Validate publication evidence and check its prior ref dependencies.
///
/// `visibility_index` keeps the closures that evidence borrows, see
/// [`GitVisibilityIndex::keep_bases`].
pub fn visibility_is_ready(
    transaction: &CapsuleTransaction,
    delta: Option<&CapsuleVisibilityDelta>,
    refs: &BTreeMap<String, String>,
    visibility_index: &crate::git_visibility::GitVisibilityIndex,
) -> Result<bool> {
    if transaction
        .edits()
        .iter()
        .any(|edit| refs.get(edit.ref_name()).map(String::as_str) != edit.expected_old())
    {
        return Ok(false);
    }
    let Some(delta) = delta else {
        return Ok(true);
    };
    // Transactions have unique refs. Count matched rows without copying OID lists;
    // unmatched evidence still fails before it can authorize a publication.
    let evidence = delta.edits();
    let mut matched = 0;
    for edit in transaction.edits() {
        let Some(new_oid) = edit.new_oid() else {
            if evidence.get(edit.ref_name()).is_some() {
                return Err(corrupt_path(
                    "capsule Git visibility",
                    "deleted ref has visibility evidence",
                ));
            }
            continue;
        };
        let Some(visibility) = evidence.get(edit.ref_name()) else {
            return Err(corrupt_path(
                "capsule Git visibility",
                "live ref edit has no visibility evidence",
            ));
        };
        matched += 1;
        visibility.validate()?;
        if visibility.new_oid != new_oid {
            return Err(corrupt_path(
                "capsule Git visibility",
                "visibility evidence does not match its ref edit",
            ));
        }
        if !visibility.extends(edit.expected_old()) {
            return Err(corrupt_path(
                "capsule Git visibility",
                "visibility evidence does not match the expected old ref",
            ));
        }
        if edit.expected_old().is_some() && !visibility_index.contains_ref(edit.ref_name()) {
            return Ok(false);
        }
    }
    if evidence.len() != matched {
        return Err(corrupt_path(
            "capsule Git visibility",
            "visibility evidence contains an uncommitted ref",
        ));
    }
    Ok(index_order(transaction, Some(delta), visibility_index)?.is_some())
}

/// Apply transaction-bound visibility evidence to a complete captured index.
pub fn apply_transaction_visibility_index(
    transaction: &CapsuleTransaction,
    delta: Option<&CapsuleVisibilityDelta>,
    index: &mut GitVisibilityIndex,
) -> Result<()> {
    if let Some(delta) = delta
        && transaction.edits().len() == delta.edits().len()
        && transaction.edits().iter().all(|edit| {
            edit.expected_old().is_none()
                && edit.new_oid().is_some_and(|new| {
                    delta
                        .edits()
                        .get(edit.ref_name())
                        .is_some_and(|visibility| {
                            visibility.old_oid.is_none() && visibility.new_oid == new
                        })
                })
        })
        && index.apply_initial_shared_ref_edits(delta.edits())?
    {
        return Ok(());
    }
    let order = index_order(transaction, delta, index)?.ok_or_else(|| {
        corrupt_path(
            "capsule Git visibility",
            "visibility edit borrows a closure that nothing supplies",
        )
    })?;
    let evidence = delta.map(|delta| delta.edits());
    let mut matched = 0;
    for edit in order.into_iter().map(|index| &transaction.edits()[index]) {
        let Some(new_oid) = edit.new_oid() else {
            if evidence
                .and_then(|rows| rows.get(edit.ref_name()))
                .is_some()
            {
                return Err(corrupt_path(
                    "capsule Git visibility",
                    "deleted ref has visibility evidence",
                ));
            }
            index.remove_ref(edit.ref_name());
            continue;
        };
        let visibility = evidence
            .and_then(|rows| rows.get(edit.ref_name()))
            .ok_or_else(|| {
                corrupt_path(
                    "capsule Git visibility",
                    "live ref edit has no visibility evidence",
                )
            })?;
        matched += 1;
        if visibility.new_oid != new_oid {
            return Err(corrupt_path(
                "capsule Git visibility",
                "visibility evidence does not match its ref edit",
            ));
        }
        if !visibility.extends(edit.expected_old()) {
            return Err(corrupt_path(
                "capsule Git visibility",
                "visibility evidence does not match the expected old ref",
            ));
        }
        let name = edit.ref_name().to_owned();
        if visibility.borrows {
            index.apply_borrowed_ref_edit(name, visibility)?;
        } else {
            index.apply_ref_edit(name, visibility)?;
        }
    }
    if evidence.is_some_and(|rows| rows.len() != matched) {
        return Err(corrupt_path(
            "capsule Git visibility",
            "visibility evidence contains an uncommitted ref",
        ));
    }
    Ok(())
}

fn corrupt_path(path: impl Into<String>, reason: impl Into<String>) -> MetadataError {
    MetadataError::CorruptObject {
        path: path.into(),
        reason: reason.into(),
    }
}

#[cfg(test)]
#[path = "captured_visibility_tests.rs"]
mod tests;
