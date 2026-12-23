//! Captured visibility closure layers; physical presence never grants membership.
use super::pointer::paged::MAX_CATALOG_BYTES;
use crate::capsule_protocol::{
    CapsuleControl, CapsuleTransaction, CapsuleVisibilityDelta, CapsuleVisibilityReader,
    LayeredVisibilityReader, VisibilityChange, VisibilityEditHeader,
};
use crate::error::{MetadataError, Result};
use crate::git_visibility::{GitVisibilityIndex, decode_oid, encode_oid};
use crate::pages::PageWork;
use crab_storage::Store;
use futures_util::StreamExt;
use std::collections::BTreeMap;
use std::sync::Arc;

/// Tip evidence reads in flight while one many-ref control applies.
const TIP_READS: usize = 16;

/// Largest edit that a layer answers from memory instead of its pages.
///
/// An ordinary push changes a few objects, and one ref can own thousands of
/// layers. Only a copied closure is larger. Its pages stay on demand.
const LOADED_EDIT: u64 = 1024;

/// Changed objects one capture keeps in memory. Later edits stay paged.
const LOADED_OBJECTS: u64 = 1 << 20;

/// Reconcile captured controls against complete or paged visibility evidence.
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
        let found = self.find(oids, &[], usize::MAX).await?;
        Ok(found.into_iter().map(|found| found == Some(true)).collect())
    }

    /// Answer [`Self::contains_any`] from the `likely` refs first and then from
    /// the refs that changed last.
    ///
    /// Each checkpoint closure can cost page reads. Stop after `closures` of them
    /// and leave the other objects undecided as `None`. Before asking for those,
    /// read the whole checkpoint once with [`Self::load_checkpoint`].
    pub async fn find(
        &self,
        oids: &[[u8; 20]],
        likely: &[&str],
        closures: usize,
    ) -> Result<Vec<Option<bool>>> {
        admit_query(oids)?;
        match self {
            Self::Complete(index) => Ok(oids
                .iter()
                .map(|oid| Some(index.contains_hex_in_any_ref(&encode_oid(oid))))
                .collect()),
            Self::Paged(index) => index.find(oids, likely, closures).await,
        }
    }

    /// Check batched object membership in one current closure, in requested order.
    ///
    /// An absent ref holds nothing. The bounds match [`Self::contains_any`].
    pub async fn contains_in_ref(&self, name: &str, oids: &[[u8; 20]]) -> Result<Vec<bool>> {
        admit_query(oids)?;
        match self {
            Self::Complete(index) => Ok(oids
                .iter()
                .map(|oid| index.contains_in_ref(name, oid))
                .collect()),
            Self::Paged(index) => match index.refs.get(name) {
                Some(layer) => index.contains(Some(*layer), oids).await,
                None => Ok(vec![false; oids.len()]),
            },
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

    /// List one current closure in ascending order, or `None` for an absent ref.
    ///
    /// This reads whole sets. Ask for single objects with [`Self::contains_in_ref`].
    pub async fn objects_in_ref(&self, name: &str) -> Result<Option<Vec<[u8; 20]>>> {
        match self {
            Self::Complete(index) => Ok(complete_closure(index, name)),
            Self::Paged(index) => index.objects_in_ref(name).await,
        }
    }

    /// Hold the checkpoint's closures in memory for an operation with many questions.
    ///
    /// One read of the whole section is cheaper than the pages of many closures.
    /// Other copies stay paged, so drop this one with its operation.
    pub async fn load_checkpoint(&mut self) -> Result<()> {
        if let Self::Paged(index) = self
            && let Initial::Paged(reader) = &index.initial
        {
            let complete = reader.index(&index.store).await?;
            Arc::make_mut(index).initial = Initial::Complete(Arc::new(complete));
        }
        Ok(())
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

fn complete_closure(index: &GitVisibilityIndex, name: &str) -> Option<Vec<[u8; 20]>> {
    index.contains_ref(name).then(|| {
        let mut objects = index.objects_for_refs([name]);
        objects.sort_unstable();
        objects
    })
}

/// One ref closure, as its difference from the closure of `parent`.
struct Layer {
    parent: Option<usize>,
    evidence: Evidence,
}

enum Evidence {
    /// The named ref's closure in the captured checkpoint.
    Initial(String),
    Loaded {
        changes: Changes,
        replaces: bool,
    },
    Paged {
        reader: Arc<CapsuleVisibilityReader>,
        header: Arc<VisibilityEditHeader>,
    },
}

/// Both complete change sets of one edit, in ascending order and disjoint.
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
    /// Rule out objects that no checkpoint closure can hold.
    async fn may_contain(&self, store: &Store, oids: &[[u8; 20]]) -> Result<Vec<bool>> {
        match self {
            Self::Complete(_) => Ok(vec![true; oids.len()]),
            Self::Paged(reader) => reader.dictionary_contains(store, oids).await,
        }
    }

    async fn objects(&self, store: &Store, name: &str) -> Result<Vec<[u8; 20]>> {
        match self {
            Self::Complete(index) => Ok(complete_closure(index, name)),
            Self::Paged(reader) => reader.objects_in_ref(store, name).await,
        }?
        .ok_or_else(|| corrupt_path("checkpoint visibility", "captured initial ref is absent"))
    }

    async fn contains(&self, store: &Store, name: &str, oids: &[[u8; 20]]) -> Result<Vec<bool>> {
        match self {
            Self::Complete(index) => Ok(oids
                .iter()
                .map(|oid| index.contains_in_ref(name, oid))
                .collect()),
            Self::Paged(reader) => {
                reader
                    .contains_in_ref(store, name, oids)
                    .await?
                    .ok_or_else(|| {
                        corrupt_path("checkpoint visibility", "captured initial ref is absent")
                    })
            }
        }
    }
}

/// Retain immutable prior ref closures while applying authenticated visibility edits.
///
/// Copies share every applied layer, so a later capture can extend an earlier one.
#[derive(Clone)]
pub struct CapturedVisibility {
    store: Store,
    initial: Initial,
    layers: Vec<Arc<Layer>>,
    refs: BTreeMap<String, usize>,
    /// Changed objects that the layers hold in memory.
    loaded: u64,
}

impl CapturedVisibility {
    /// Seed captured closures from complete authenticated visibility evidence.
    #[must_use]
    pub fn new(
        store: Store,
        initial: GitVisibilityIndex,
        names: impl Iterator<Item = String>,
    ) -> Self {
        let names = names
            .filter(|name| initial.contains_ref(name))
            .collect::<Vec<_>>();
        Self::seed(store, Initial::Complete(Arc::new(initial)), names)
    }

    /// Seed captured closures from the checkpoint's authenticated visibility pages.
    pub async fn from_checkpoint(
        store: Store,
        reader: Arc<LayeredVisibilityReader>,
        names: impl Iterator<Item = String>,
    ) -> Result<Self> {
        let names = names.collect::<Vec<_>>();
        let borrowed = names.iter().map(String::as_str).collect::<Vec<_>>();
        let present = reader.refs_present(&store, &borrowed).await?;
        let names = names
            .into_iter()
            .zip(present)
            .filter_map(|(name, present)| present.then_some(name))
            .collect();
        Ok(Self::seed(store, Initial::Paged(reader), names))
    }

    fn seed(store: Store, initial: Initial, names: Vec<String>) -> Self {
        let mut layers = Vec::new();
        let mut refs = BTreeMap::new();
        for name in names {
            refs.insert(name.clone(), layers.len());
            layers.push(Arc::new(Layer {
                parent: None,
                evidence: Evidence::Initial(name),
            }));
        }
        Self {
            store,
            initial,
            layers,
            refs,
            loaded: 0,
        }
    }

    fn layer(&self, index: usize) -> Result<&Layer> {
        self.layers
            .get(index)
            .map(AsRef::as_ref)
            .ok_or_else(|| corrupt_path("capsule Git visibility", "closure parent is invalid"))
    }

    async fn contains(&self, layer: Option<usize>, oids: &[[u8; 20]]) -> Result<Vec<bool>> {
        self.resolve(layer, oids, None).await
    }

    /// Walk one closure's layers from its newest change to the checkpoint.
    ///
    /// `initial` can rule objects out of every checkpoint closure beforehand.
    async fn resolve(
        &self,
        layer: Option<usize>,
        oids: &[[u8; 20]],
        initial: Option<&[bool]>,
    ) -> Result<Vec<bool>> {
        let mut result = vec![false; oids.len()];
        let mut pending = (0..oids.len()).collect::<Vec<_>>();
        let mut next = layer;
        while let Some(index) = next
            && !pending.is_empty()
        {
            let layer = self.layer(index)?;
            match &layer.evidence {
                Evidence::Initial(name) => {
                    pending.retain(|position| initial.is_none_or(|initial| initial[*position]));
                    if pending.is_empty() {
                        break;
                    }
                    let present = self
                        .initial
                        .contains(&self.store, name, &select(oids, &pending))
                        .await?;
                    for (position, present) in pending.drain(..).zip(present) {
                        result[position] = present;
                    }
                }
                Evidence::Loaded { changes, replaces } => pending.retain(|position| {
                    let change = changes.get(&oids[*position]);
                    result[*position] = change == Some(VisibilityChange::Added);
                    change.is_none() && !replaces
                }),
                Evidence::Paged { reader, header } => {
                    let mut changes = reader
                        .lookup(&self.store, header.name(), &select(oids, &pending))
                        .await?
                        .ok_or_else(|| {
                            corrupt_path("capsule Git visibility", "required edit is absent")
                        })?
                        .into_iter();
                    pending.retain(|position| {
                        let change = changes.next().flatten();
                        result[*position] = change == Some(VisibilityChange::Added);
                        change.is_none() && !header.replaces()
                    });
                }
            }
            next = layer.parent;
        }
        Ok(result)
    }

    async fn find(
        &self,
        oids: &[[u8; 20]],
        likely: &[&str],
        closures: usize,
    ) -> Result<Vec<Option<bool>>> {
        // Most asked objects are new. One dictionary read spares every ref that
        // did not change since the checkpoint its own closure lookup.
        let retained = self.initial.may_contain(&self.store, oids).await?;
        let mut search = Search {
            result: vec![Some(false); oids.len()],
            pending: (0..oids.len()).collect(),
            retained,
            closures,
        };
        let mut first = Vec::with_capacity(likely.len());
        for layer in likely.iter().filter_map(|name| self.refs.get(*name)) {
            if !first.contains(layer) {
                first.push(*layer);
            }
        }
        self.search(oids, &first, &mut search).await?;
        if !search.pending.is_empty() {
            // Every change adds a layer behind the checkpoint's own.
            let mut others = self.refs.values().copied().collect::<Vec<_>>();
            others.sort_unstable_by_key(|layer| std::cmp::Reverse(*layer));
            others.retain(|layer| !first.contains(layer));
            self.search(oids, &others, &mut search).await?;
        }
        Ok(search.result)
    }

    /// Ask one closure after another about the objects that none held so far.
    async fn search(&self, oids: &[[u8; 20]], layers: &[usize], search: &mut Search) -> Result<()> {
        let mut known = search.known();
        for layer in layers {
            // A checkpoint closure holds nothing that its dictionary lacks.
            if known.contains(&true) {
                let Some(closures) = search.closures.checked_sub(1) else {
                    for position in search.pending.drain(..) {
                        search.result[position] = None;
                    }
                    break;
                };
                search.closures = closures;
            } else if matches!(self.layer(*layer)?.evidence, Evidence::Initial(_)) {
                continue;
            }
            let mut found = self
                .resolve(Some(*layer), &select(oids, &search.pending), Some(&known))
                .await?
                .into_iter();
            let result = &mut search.result;
            search.pending.retain(|position| {
                let found = found.next().unwrap_or_default();
                result[*position] = Some(found);
                !found
            });
            if search.pending.is_empty() {
                break;
            }
            known = search.known();
        }
        Ok(())
    }

    async fn objects_in_ref(&self, name: &str) -> Result<Option<Vec<[u8; 20]>>> {
        let mut next = self.refs.get(name).copied();
        if next.is_none() {
            return Ok(None);
        }
        // The newest change of an object decides, so read the layers newest first.
        let mut decided = BTreeMap::new();
        let mut objects = Vec::new();
        while let Some(index) = next {
            let layer = self.layer(index)?;
            let loaded;
            let (changes, replaces) = match &layer.evidence {
                Evidence::Initial(name) => {
                    objects = self.initial.objects(&self.store, name).await?;
                    break;
                }
                Evidence::Loaded { changes, replaces } => (changes, *replaces),
                Evidence::Paged { reader, header } => {
                    loaded = Changes::load(reader, &self.store, header).await?;
                    (&loaded, header.replaces())
                }
            };
            if replaces {
                objects.clone_from(&changes.added);
                break;
            }
            for (oids, present) in [(&changes.added, true), (&changes.removed, false)] {
                for oid in oids {
                    decided.entry(*oid).or_insert(present);
                }
            }
            next = layer.parent;
        }
        objects.retain(|oid| !decided.contains_key(oid));
        objects.extend(
            decided
                .into_iter()
                .filter_map(|(oid, present)| present.then_some(oid)),
        );
        objects.sort_unstable();
        Ok(Some(objects))
    }

    async fn first_ref(&self, object: [u8; 20]) -> Result<Option<usize>> {
        for index in self.refs.values() {
            if self.contains(Some(*index), &[object]).await?[0] {
                return Ok(Some(*index));
            }
        }
        Ok(None)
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
        for (edit, header) in control.transaction().edits().iter().zip(headers) {
            let Some(header) = header else {
                continue;
            };
            if edit.expected_old().is_some() && !self.refs.contains_key(edit.ref_name()) {
                return Ok(false);
            }
            if edit.expected_old().is_none()
                && !header.replaces()
                && let Some(old) = header.old_oid()
                && self.first_ref(decode_oid(old)?).await?.is_none()
            {
                return Ok(false);
            }
        }
        Ok(true)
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
        let headers = headers
            .into_iter()
            .map(|header| header.map(Arc::new))
            .collect::<Vec<_>>();
        // A tip's own edit evidence does not depend on earlier closure layers.
        // Serial reads cost one storage round trip per page per ref, so read
        // later tips ahead. Consumption stays in edit order: closure checks and
        // their errors keep sequential precedence. The first read runs alone to
        // warm the pages every tip shares.
        let store = self.store.clone();
        let mut reads = headers
            .iter()
            .map(|header| {
                let load = header.as_ref().is_some_and(|header| {
                    let count = u64::from(header.added_count()) + u64::from(header.removed_count());
                    let load = count <= LOADED_EDIT && self.loaded + count <= LOADED_OBJECTS;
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
        for (edit, header) in edits.iter().zip(headers) {
            let tip = tips.next().await;
            let Some(header) = header else {
                self.refs.remove(edit.ref_name());
                continue;
            };
            let mut parent = self.refs.get(edit.ref_name()).copied();
            if parent.is_none()
                && !header.replaces()
                && let Some(old) = header.old_oid()
            {
                parent = self.first_ref(decode_oid(old)?).await?;
            }
            if let Some(old) = header.old_oid()
                && !self.contains(parent, &[decode_oid(old)?]).await?[0]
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
                None if !header.replaces() => self.contains(parent, &[new]).await?[0],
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
            if self.contains(parent, removed).await?.contains(&false) {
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
            self.refs
                .insert(edit.ref_name().to_owned(), self.layers.len());
            self.layers.push(Arc::new(Layer { parent, evidence }));
        }
        Ok(())
    }
}

/// Progress of one question over several closures.
struct Search {
    result: Vec<Option<bool>>,
    /// Positions of the objects that no asked closure holds.
    pending: Vec<usize>,
    /// Whether the checkpoint's dictionary has each object.
    retained: Vec<bool>,
    /// Checkpoint closures that may still be asked.
    closures: usize,
}

impl Search {
    /// Whether the checkpoint's dictionary has each pending object.
    fn known(&self) -> Vec<bool> {
        let known = self.pending.iter().map(|position| self.retained[*position]);
        known.collect()
    }
}

fn select(oids: &[[u8; 20]], positions: &[usize]) -> Vec<[u8; 20]> {
    positions.iter().map(|position| oids[*position]).collect()
}

/// Validate publication evidence and check its prior ref dependencies.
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
        match edit.expected_old() {
            Some(expected_old) => {
                if visibility.old_oid.as_deref() != Some(expected_old) {
                    return Err(corrupt_path(
                        "capsule Git visibility",
                        "visibility evidence does not match the expected old ref",
                    ));
                }
                if !visibility_index.contains_ref(edit.ref_name()) {
                    return Ok(false);
                }
            }
            None if visibility.replaces => {}
            None => {
                let Some(old_oid) = visibility.old_oid.as_deref() else {
                    continue;
                };
                if !visibility_index.contains_hex_in_any_ref(old_oid) {
                    return Ok(false);
                }
            }
        }
    }
    if evidence.len() != matched {
        return Err(corrupt_path(
            "capsule Git visibility",
            "visibility evidence contains an uncommitted ref",
        ));
    }
    Ok(true)
}

/// Apply transaction-bound visibility evidence to a complete captured index.
pub fn apply_transaction_visibility_index(
    transaction: &CapsuleTransaction,
    delta: Option<&CapsuleVisibilityDelta>,
    index: &mut crate::git_visibility::GitVisibilityIndex,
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
    let evidence = delta.map(|delta| delta.edits());
    let mut matched = 0;
    for edit in transaction.edits() {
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
        if let Some(expected_old) = edit.expected_old()
            && visibility.old_oid.as_deref() != Some(expected_old)
        {
            return Err(corrupt_path(
                "capsule Git visibility",
                "visibility evidence does not match the expected old ref",
            ));
        }
        index.apply_ref_edit(edit.ref_name().to_owned(), visibility)?;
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
