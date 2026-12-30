//! List pending runs so that the base of a delta comes before the delta.
//!
//! A view lists the runs of one ref after those of another. But a push can store a
//! delta of an object that only a push to a later listed ref brought. Merges replace
//! neighbours and keep one encoding of each object, so from such a list two merged
//! packs could keep only deltas that build on each other.
use std::collections::HashSet;

use super::*;

type Oid = [u8; 20];

/// The bases that a pack lacks, and the objects that it holds.
struct Pack<'a> {
    bases: Vec<Oid>,
    objects: &'a [Oid],
}

/// Put each of the `pending` sources of a view behind those that its deltas need.
///
/// Sources that need nothing stay as they are listed.
pub(super) fn bases_first(
    view: &crab_read::capsule_protocol::CapsuleRepositoryView,
    pending: Vec<PackSourceDescriptor>,
) -> Result<Vec<PackSourceDescriptor>, CheckpointError> {
    let mut members = pending.iter().flat_map(PackSourceDescriptor::members);
    if members.all(|member| member.external_delta_bases().is_empty()) {
        return Ok(pending);
    }
    let packs = |source: &PackSourceDescriptor| {
        let objects = view.capsule_run_member_oids().get(source.object_hash());
        let objects = objects.into_iter().flatten().map(Vec::as_slice);
        let members = source.members().iter();
        members
            .zip(objects.chain(std::iter::repeat(&[][..])))
            .map(|(member, objects)| {
                let bases = member.external_delta_bases().iter().map(|base| {
                    let oid = delta_base(base)?;
                    let oid = Oid::try_from(oid.as_bytes());
                    oid.map_err(|_| layered_admission_error("external base is not SHA-1"))
                });
                let bases = bases.collect::<Result<_, CheckpointError>>()?;
                Ok(Pack { bases, objects })
            })
            .collect::<Result<Vec<_>, CheckpointError>>()
    };
    let runs = pending.iter().map(packs).collect::<Result<Vec<_>, _>>()?;
    // A checkpoint lists every object that a ref showed before it, also a hidden one.
    let checkpoint = view.layered_checkpoint();
    let known = checkpoint.map(LayeredCheckpoint::visibility_ordinal_snapshot);
    let known = known.transpose()?.flatten();
    let known = known.map_or(&[][..], LayeredVisibilitySnapshot::objects);
    let order = order(&runs, |oid| known.binary_search(oid).is_ok())
        .ok_or_else(|| layered_admission_error("deltas of pending packs only need each other"))?;
    let mut pending = pending.into_iter().map(Some).collect::<Vec<_>>();
    Ok(order
        .into_iter()
        .filter_map(|index| pending.get_mut(index)?.take())
        .collect())
}

/// Order runs of packs by what they need, or return nothing if some only need each other.
///
/// One earlier run with a base is enough. A pack needs none for a base that the
/// checkpoint or an earlier pack of its own run holds. Later packs of its run do not
/// count, because their copy can build on this very pack.
fn order(runs: &[Vec<Pack<'_>>], is_checkpointed: impl Fn(&Oid) -> bool) -> Option<Vec<usize>> {
    let bases = runs.iter().flatten().flat_map(|pack| &pack.bases);
    let bases = bases.collect::<HashSet<_>>();
    let mut holders = HashMap::<&Oid, Vec<usize>>::new();
    let mut needs = Vec::with_capacity(runs.len());
    for (index, packs) in runs.iter().enumerate() {
        let mut needed = HashSet::new();
        for pack in packs {
            let is_own = |base| holders.get(base).and_then(|runs| runs.last()) == Some(&index);
            needed.extend(pack.bases.iter().filter(|base| !is_own(*base)));
            for oid in pack.objects.iter().filter(|oid| bases.contains(oid)) {
                holders.entry(oid).or_default().push(index);
            }
        }
        needs.push(needed);
    }
    for (index, needed) in needs.iter_mut().enumerate() {
        needed.retain(|base| {
            let mut holders = holders.get(base).into_iter().flatten();
            holders.any(|holder| *holder != index) && !is_checkpointed(base)
        });
    }
    let mut is_placed = vec![false; runs.len()];
    let mut order = Vec::with_capacity(runs.len());
    while order.len() < runs.len() {
        let placed = order.len();
        for (index, needed) in needs.iter().enumerate() {
            let is_available = |base: &Oid| {
                let mut holders = holders.get(base).into_iter().flatten();
                holders.any(|holder| is_placed[*holder])
            };
            if !is_placed[index] && needed.iter().all(is_available) {
                is_placed[index] = true;
                order.push(index);
            }
        }
        if order.len() == placed {
            return None;
        }
    }
    Some(order)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn oids(letters: &str) -> Vec<Oid> {
        letters.bytes().map(|letter| [letter; 20]).collect()
    }

    /// Order runs whose packs read `bases>objects`, where each letter is an object.
    fn ordered(runs: &[&str], checkpointed: &str) -> Option<Vec<usize>> {
        let packs = |run: &&str| {
            let packs = run.split(' ').map(|pack| pack.split_once('>').unwrap());
            let packs = packs.map(|(bases, objects)| (oids(bases), oids(objects)));
            packs.collect::<Vec<_>>()
        };
        let runs = runs.iter().map(packs).collect::<Vec<_>>();
        let runs = runs.iter().map(|packs| {
            let packs = packs.iter().map(|(bases, objects)| Pack {
                bases: bases.clone(),
                objects,
            });
            packs.collect()
        });
        let runs = runs.collect::<Vec<_>>();
        order(&runs, |oid| checkpointed.as_bytes().contains(&oid[0]))
    }

    #[test]
    fn runs_stay_as_listed_if_nothing_later_holds_their_bases() {
        for (runs, checkpointed) in [
            (&[">b", "b>x", "x>y"][..], ""),
            // One run can pack a base and then use it.
            (&[">b b>x", ">y"], ""),
            // A revert packs the older version again, now as a delta of the newer one.
            (&["b>x", "x>b"], "b"),
            // Nothing lists this base, so no order can bring it forward.
            (&["u>x", ">y"], ""),
        ] {
            assert_eq!(ordered(runs, checkpointed), Some((0..runs.len()).collect()));
        }
    }

    #[test]
    fn runs_follow_one_that_holds_their_base() {
        for (runs, expected) in [
            (&["b>x", ">z", ">b"][..], &[1, 2, 0][..]),
            (&["y>z", "b>y", ">b"], &[2, 1, 0]),
            // The first copy of the base builds on the run that needs it.
            (&["x>b", "b>x", ">b"], &[2, 1, 0]),
            (&["b>x x>b", ">b"], &[1, 0]),
        ] {
            assert_eq!(ordered(runs, "").as_deref(), Some(expected));
        }
    }

    #[test]
    fn runs_that_only_need_each_other_have_no_order() {
        assert_eq!(ordered(&[">y", "b>x", "x>b"], ""), None);
    }
}
