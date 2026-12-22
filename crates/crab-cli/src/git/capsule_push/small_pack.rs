//! Reuse the verified physical commit walk for bounded, ordinary Git updates.

use super::{PreparedGitPush, Result, check_cancelled};
use crab_git::incoming_pack::BaseObject;
use crab_git::pack_stream::{
    PackResolver, PackScanner, ResolvedObject, StreamLimits, WindowedSource,
};
use gix_hash::ObjectId;
use gix_object::{Find, FindHeader, Kind};
use std::collections::BTreeMap;
use std::io::Error;
use tokio_util::sync::CancellationToken;

const MAX_OBJECTS: u32 = 1024;
// Many generated files can compress into a small merge pack. Budget their
// aggregate separately from the largest allocation and the wire payload.
const MAX_OBJECT_BYTES: usize = 4 * 1024 * 1024;
const MAX_INPUT_BYTES: usize = 32 * 1024 * 1024;
const MAX_PACK_BYTES: u64 = 4 * 1024 * 1024;

// Ancestry, exclusion and pointer checks reuse the same physical commits
// and trees. Bound the per-push cache by both payload and entry count.
const MAX_BRANCH_OBJECT_BYTES: usize = 64 * 1024;

#[derive(Default)]
struct BranchCache {
    objects: BTreeMap<ObjectId, (Kind, Vec<u8>)>,
    bytes: usize,
}

impl gix_pack::cache::Object for BranchCache {
    fn put(&mut self, id: ObjectId, kind: Kind, data: &[u8]) {
        if self.objects.len() < 64
            && data.len() <= 4 * MAX_BRANCH_OBJECT_BYTES - self.bytes
            && data.len() <= MAX_BRANCH_OBJECT_BYTES
            && matches!(kind, Kind::Commit | Kind::Tree)
        {
            self.bytes += data.len();
            self.objects.insert(id, (kind, data.to_vec()));
        }
    }

    fn get(&mut self, id: &ObjectId, out: &mut Vec<u8>) -> Option<Kind> {
        let (kind, data) = self.objects.get(id)?;
        out.clear();
        out.extend_from_slice(data);
        Some(*kind)
    }
}

pub(super) fn prime_branch(database: &mut gix_odb::Handle, tip: ObjectId) -> bool {
    database.set_object_cache(|| Box::<BranchCache>::default());
    let mut buf = Vec::new();
    let Ok(Some(object)) = database.try_find(&tip, &mut buf) else {
        return false;
    };
    if object.kind != Kind::Commit || object.verify_checksum(&tip).is_err() {
        return false;
    }
    // A verified commit cannot peel as a tag. Its first parent is only a
    // prefetch hint while the grant is in flight. All checks below still
    // use the authenticated remote tip and verify the bytes they consume.
    let decode = |data: &[u8]| {
        let commit = gix_object::CommitRef::from_bytes(data, gix_hash::Kind::Sha1).ok()?;
        Some((commit.tree(), commit.parents().next()))
    };
    let small = |oid: &ObjectId| matches!(database.try_header(oid), Ok(Some(header)) if header.size <= MAX_BRANCH_OBJECT_BYTES as u64);
    if let Some((tree, Some(parent))) = decode(object.data)
        && small(&parent)
        && let Ok(Some(previous)) = database.try_find(&parent, &mut buf)
        && previous.kind == Kind::Commit
        && previous.verify_checksum(&parent).is_ok()
        && let Some((old, _)) = decode(previous.data)
        && old != tree
        && small(&tree)
        && small(&old)
    {
        let _ = database.try_find(&tree, &mut buf);
        let _ = database.try_find(&old, &mut buf);
    }
    true
}

#[derive(Default)]
pub(super) struct Objects {
    data: BTreeMap<ObjectId, BaseObject>,
    size: usize,
}

impl Objects {
    pub(super) fn insert(&mut self, oid: ObjectId, object: &BaseObject) -> bool {
        if self.data.contains_key(&oid) {
            return true;
        }
        if self.data.len() >= MAX_OBJECTS as usize
            || object.data.len() > MAX_OBJECT_BYTES
            || object.data.len() > MAX_INPUT_BYTES - self.size
        {
            return false;
        }
        self.size += object.data.len();
        self.data.insert(
            oid,
            BaseObject {
                kind: object.kind,
                data: object.data.clone(),
            },
        );
        true
    }

    pub(super) fn prepare(
        self,
        limit: u64,
        cancel: &CancellationToken,
    ) -> Result<Option<PreparedGitPush>> {
        if self.data.is_empty() {
            return Ok(None);
        }
        // Leave pointer handling and malformed-object diagnostics to the full
        // path. Never treat a failed inspection as proof of a Git-only push.
        for (oid, object) in &self.data {
            if !matches!(
                crab_git::receive_plan::check_object(*oid, object.kind, &object.data),
                Ok(crab_git::PointerKind::NotAPointer)
            ) {
                return Ok(None);
            }
        }
        let objects = self
            .data
            .values()
            .map(|obj| (obj.kind, obj.data.as_slice()))
            .collect::<Vec<_>>();
        let maximum = if limit == 0 {
            MAX_PACK_BYTES
        } else {
            limit.min(MAX_PACK_BYTES)
        };
        let pack =
            match crab_git::pack_writer::pack_slices(&objects, maximum, || cancel.is_cancelled()) {
                Ok(pack) => pack,
                Err(crab_git::pack_writer::Error::Limit) => return Ok(None),
                Err(crab_git::pack_writer::Error::Cancelled) => {
                    return Err(super::CrabError::Cancelled);
                }
                Err(error) => return Err(Error::other(error).into()),
            };
        check_cancelled(cancel)?;
        let limits = StreamLimits {
            max_pack_bytes: maximum,
            max_objects: MAX_OBJECTS,
            max_object_bytes: MAX_OBJECT_BYTES,
            max_inflated_bytes: MAX_INPUT_BYTES as u64,
            max_delta_depth: 0,
            max_cache_bytes: 0,
        };
        let mut scanner = PackScanner::new(limits);
        scanner.feed(&pack).map_err(Error::other)?;
        let table = scanner.finish().map_err(Error::other)?;
        let mut resolver =
            PackResolver::new(&table, limits, || cancel.is_cancelled()).map_err(Error::other)?;
        // Full entries have no delta bases. Require every reconstructed ID,
        // kind and body to match the checked input before using the sidecars.
        let mut source = WindowedSource::new(
            |_, _| Err("unexpected delta in full pack".into()),
            table.size(),
            table.size(),
            1,
        );
        let mut expected = self.data.iter();
        let mut verify = |object: ResolvedObject<'_>| {
            if expected.next().is_some_and(|(id, entry)| {
                *id == object.oid && entry.kind == object.kind && entry.data == object.data
            }) {
                Ok(())
            } else {
                Err("reconstructed Git object differs from the local walk".into())
            }
        };
        resolver
            .feed(&pack, &mut source, &mut verify)
            .map_err(Error::other)?;
        let indexed = resolver
            .finish(&mut source, &mut verify)
            .map_err(Error::other)?;
        if indexed.object_count as usize != self.data.len() {
            return Err(super::CrabError::Internal("incomplete Git pack".into()));
        }
        let pack = crab_metadata::capsule_protocol::CapsuleGitPack::new(
            pack.into(),
            indexed.index.into(),
            indexed.reverse_index.into(),
            indexed.kinds.into(),
            indexed.checksum.to_string(),
            u64::from(indexed.object_count),
        )?;
        Ok(Some(PreparedGitPush {
            packs: vec![pack],
            pointers: Vec::new(),
            visibility_objects: Some(self.data.into_keys().collect()),
            lfs_delta_empty: true,
        }))
    }
}
