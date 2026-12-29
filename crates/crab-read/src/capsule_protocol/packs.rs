//! The physical Git packs of a captured view and what each of them holds.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use bytes::Bytes;
use crab_metadata::capsule_protocol::{
    CapsuleRunAdmission, PackMemberDescriptor, PackRange, PackSourceDescriptor, PackSourceKind,
};
use crab_metadata::git_object_locator::GitPackInventoryEntry;
use crab_remote_git::{PackInventory, RemoteGitPackSource, RemoteGitSidecarRange};
use crab_storage::{Store, StoreLayout};
use crab_xet::hash::MerkleHash;
use gix_hash::ObjectId;
use object_store::path::Path as ObjectPath;

use super::{
    CapsuleRepositoryView, LayeredMemberRead, OpenedRun, capsule_run_member_oids_by_pack,
    corrupt_path, layered_range_bytes,
};
use crate::Result;

/// One distinct pack of a view and where an authenticated source holds it.
pub(super) struct PlacedPack<'a> {
    pub(super) pack_id: MerkleHash,
    pub(super) source: &'a PackSourceDescriptor,
    member: &'a PackMemberDescriptor,
    /// The member's index, or an equal one that its run keeps in a shared pool.
    index: &'a PackRange,
}

/// Locate every distinct pack of these sources, each with the indexes to read for it.
pub(super) fn placed_packs<'a>(
    sources: impl IntoIterator<Item = (&'a PackSourceDescriptor, Option<&'a [PackRange]>)>,
) -> Result<Vec<PlacedPack<'a>>> {
    let mut seen = HashSet::new();
    let mut members = HashMap::<_, &PackMemberDescriptor>::new();
    let mut placed = Vec::new();
    for (source, indexes) in sources {
        // A run after the checkpoint can also belong to it.
        if !seen.insert(source.object_hash()) {
            continue;
        }
        for (position, member) in source.members().iter().enumerate() {
            let pack_id = member_pack_id(member)?;
            if let Some(earlier) = members.insert(pack_id, member) {
                if !earlier.has_same_content(member) {
                    return Err(corrupt_path(
                        "capsule Git pack",
                        "sources disagree about one pack identity",
                    ));
                }
                continue;
            }
            let index = match indexes {
                None => member.index(),
                Some(indexes) => {
                    let index = indexes.get(position).ok_or_else(|| {
                        corrupt_path("capsule Git index", "run index directory is incomplete")
                    })?;
                    if index.length() != member.index().length()
                        || index.blake3() != member.index().blake3()
                    {
                        return Err(corrupt_path(
                            "capsule Git index",
                            "pooled index disagrees with its member",
                        ));
                    }
                    index
                }
            };
            placed.push(PlacedPack {
                pack_id,
                source,
                member,
                index,
            });
        }
    }
    Ok(placed)
}

impl PlacedPack<'_> {
    pub(super) fn entry(&self) -> GitPackInventoryEntry {
        GitPackInventoryEntry {
            pack_id: self.pack_id,
            object_count: self.member.object_count(),
            pack_size: self.member.pack().length(),
        }
    }

    pub(super) fn read(&self, layout: &StoreLayout<Store>) -> LayeredMemberRead {
        LayeredMemberRead {
            source_path: self.path(layout),
            source_size: self.source.object_size(),
            pack_id: self.pack_id,
            member: self.member.clone(),
        }
    }

    /// Read the pack from the resident bytes of its whole source.
    pub(super) fn resident(&self, bytes: &Bytes) -> Result<RemoteGitPackSource> {
        Ok(RemoteGitPackSource::inline(
            layered_range_bytes(bytes, 0, self.member.pack())?,
            layered_range_bytes(bytes, 0, self.index)?,
            layered_range_bytes(bytes, 0, self.member.reverse_index())?,
            Some(layered_range_bytes(bytes, 0, self.member.locator())?),
        )?)
    }

    /// Read ranges of the source once something needs them, and verify each.
    fn lazy(&self, layout: &StoreLayout<Store>) -> Result<RemoteGitPackSource> {
        let sidecar = |range: &PackRange| RemoteGitSidecarRange {
            offset: range.offset(),
            length: range.length(),
            blake3: range.blake3().to_owned(),
        };
        let bases = self.member.external_delta_bases().iter();
        let bases = bases
            .map(|base| ObjectId::from_hex(base.as_bytes()))
            .collect::<std::result::Result<_, _>>()
            .map_err(|error| corrupt_path("capsule Git pack", error.to_string()))?;
        Ok(RemoteGitPackSource::embedded_lazy_index(
            self.path(layout),
            self.member.pack().offset(),
            self.member.pack().length(),
            self.source.object_size(),
            sidecar(self.index),
            sidecar(self.member.reverse_index()),
        )?
        .with_lazy_kinds(sidecar(self.member.locator()), bases)?)
    }

    fn path(&self, layout: &StoreLayout<Store>) -> ObjectPath {
        match self.source.kind() {
            PackSourceKind::CapsuleRun => layout.capsule_path(self.source.object_hash()),
            PackSourceKind::PackLayer => layout.capsule_pack_layer_path(self.source.object_hash()),
        }
    }
}

fn member_pack_id(member: &PackMemberDescriptor) -> Result<MerkleHash> {
    MerkleHash::from_hex(member.pack().blake3())
        .map_err(|error| corrupt_path("capsule Git pack", error.to_string()))
}

/// Group an exact admission by the run's pack members.
pub(super) fn objects_by_member(
    admission: &CapsuleRunAdmission,
    members: usize,
) -> Result<Vec<Vec<[u8; 20]>>> {
    let mut objects = vec![Vec::new(); members];
    for (oid, holders) in admission.entries() {
        for member in holders {
            objects
                .get_mut(*member as usize)
                .ok_or_else(|| {
                    corrupt_path("capsule run admission", "member ordinal is out of bounds")
                })?
                .push(*oid);
        }
    }
    Ok(objects)
}

fn add_packs(
    packs: &mut PackInventory,
    layout: &StoreLayout<Store>,
    placed: &[PlacedPack<'_>],
) -> Result<()> {
    for pack in placed {
        packs.add(pack.entry(), Some(pack.lazy(layout)?))?;
    }
    Ok(())
}

/// Tell lookups what each run's packs hold, and search the packs of large runs first.
fn list_runs(packs: &mut PackInventory, runs: &[Arc<OpenedRun>]) -> Result<()> {
    let mut lists = Vec::new();
    let mut unlisted = Vec::new();
    for run in runs {
        let Some((source, _)) = &run.source else {
            continue;
        };
        let ids = source.members().iter().map(member_pack_id);
        let ids = ids.collect::<Result<Vec<_>>>()?;
        match &run.objects {
            Some(objects) => lists.extend(ids.into_iter().zip(objects.iter().cloned())),
            None => unlisted.extend(ids),
        }
    }
    packs.list(lists)?;
    if !unlisted.is_empty() {
        packs.prefer(unlisted)?;
    }
    Ok(())
}

/// Add the packs of later runs to a copy of `known`.
///
/// `None` when a run repeats a known pack: only the complete inventory
/// compares what the sources say about it.
pub(super) fn with_later_runs(
    known: &PackInventory,
    layout: &StoreLayout<Store>,
    runs: &[Arc<OpenedRun>],
) -> Result<Option<PackInventory>> {
    let sources = runs.iter().filter_map(|run| run.source.as_ref());
    let placed = placed_packs(sources.map(|(source, indexes)| (source, Some(indexes.as_ref()))))?;
    if placed.iter().any(|pack| known.contains(&pack.pack_id)) {
        return Ok(None);
    }
    let mut packs = known.clone();
    add_packs(&mut packs, layout, &placed)?;
    list_runs(&mut packs, runs)?;
    Ok(Some(packs))
}

impl CapsuleRepositoryView {
    /// Every pack of this view, where to read it and what is known of its objects.
    ///
    /// Reads nothing. A Git view keeps the result, and the views that continue
    /// from it add only their own packs.
    pub(super) fn git_packs(&self, layout: &StoreLayout<Store>) -> Result<Arc<PackInventory>> {
        let is_own = self
            .metadata_layout
            .as_ref()
            .is_some_and(|own| own.repo_prefix() == layout.repo_prefix());
        if !is_own {
            return self.locate_git_packs(layout).map(Arc::new);
        }
        if let Some(packs) = self.git_packs.get() {
            return Ok(Arc::clone(packs));
        }
        let packs = Arc::new(self.locate_git_packs(layout)?);
        Ok(Arc::clone(self.git_packs.get_or_init(|| packs)))
    }

    fn locate_git_packs(&self, layout: &StoreLayout<Store>) -> Result<PackInventory> {
        let mut packs = PackInventory::default();
        add_packs(&mut packs, layout, &placed_packs(self.pack_sources())?)?;
        if self.paged_visibility.is_some() {
            list_runs(&mut packs, self.capsule_runs.as_slice())?;
            return Ok(packs);
        }
        // Other views gather what their runs admit in tables. These lists hold
        // delta bases too, which no visibility change names.
        let mut listed = HashSet::new();
        let mut lists = Vec::new();
        for (pack_id, objects) in capsule_run_member_oids_by_pack(self)? {
            let pack_id = MerkleHash::from_hex(&pack_id)
                .map_err(|error| corrupt_path("capsule run admission", error.to_string()))?;
            listed.insert(pack_id);
            lists.push((pack_id, objects));
        }
        packs.list(lists)?;
        let recent = self.capsule_run_sources.iter();
        let recent = recent
            .flat_map(|source| source.members())
            .map(member_pack_id);
        let mut unlisted = recent.collect::<Result<Vec<_>>>()?;
        unlisted.retain(|pack_id| !listed.contains(pack_id));
        if !unlisted.is_empty() {
            packs.prefer(unlisted)?;
        }
        Ok(packs)
    }

    /// Sources of the checkpoint and of the runs after it.
    pub(super) fn pack_sources(
        &self,
    ) -> impl Iterator<Item = (&PackSourceDescriptor, Option<&[PackRange]>)> {
        let checkpoint = self.checkpoint.iter();
        let checkpoint = checkpoint.flat_map(|checkpoint| checkpoint.sources());
        checkpoint
            .map(|source| (source, None))
            .chain(self.run_pack_sources())
    }

    /// Sources of the runs after the checkpoint, with the indexes to read for their members.
    pub(super) fn run_pack_sources(
        &self,
    ) -> impl Iterator<Item = (&PackSourceDescriptor, Option<&[PackRange]>)> {
        let indexes = self.capsule_run_indexes.iter();
        self.capsule_run_sources
            .iter()
            .zip(indexes.map(|indexes| Some(indexes.as_ref())))
    }
}
