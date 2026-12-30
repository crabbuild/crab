//! The order of deltas in a response that can build on objects of its client.
//!
//! `git index-pack` resolves a delta with the client's own copy of its base if it can't
//! read the base from the pack. That is so for a base whose own chain leaves the pack, and
//! the pack can still bring it later, because a fetch may send objects that its client has.
//! Versions before 2.50 then find the delta resolved already and end the fetch. So a base
//! whose chain leaves the response stands before everything that builds on it.

use std::collections::{HashMap, HashSet};
use std::iter::successors;
use std::mem::replace;

use gix_hash::ObjectId;

/// The deltas of a response, part by part.
#[derive(Default)]
pub(crate) struct DeltaOrder {
    /// Those whose chains leave the response.
    leaving: HashSet<ObjectId>,
    /// Bases of all others. Their chains must not leave it any more.
    settled: HashSet<ObjectId>,
}

impl DeltaOrder {
    /// Order the objects of the next part and return their positions.
    ///
    /// `bases` tells what each of them builds on. It loses the base of an object that has
    /// to go out whole, because a part before this one builds on it.
    pub(crate) fn arrange(
        &mut self,
        part: &[ObjectId],
        bases: &mut [Option<ObjectId>],
        selected: &HashSet<ObjectId>,
    ) -> Vec<usize> {
        let positions = part.iter().enumerate().map(|(at, oid)| (*oid, at));
        let positions = positions.collect::<HashMap<_, _>>();
        let mut is_placed = vec![false; part.len()];
        let mut order = Vec::with_capacity(part.len());
        for at in 0..part.len() {
            let chain = successors(Some(at), |at| positions.get(&bases[*at]?).copied());
            let start = order.len();
            order.extend(chain.take_while(|at| !replace(&mut is_placed[*at], true)));
            order[start..].reverse();
        }
        for at in &order {
            bases[*at] = bases[*at].filter(|base| self.admits(part[*at], *base, selected));
        }
        order
    }

    /// Whether the next object can be a delta of `base`.
    fn admits(&mut self, oid: ObjectId, base: ObjectId, selected: &HashSet<ObjectId>) -> bool {
        if selected.contains(&base) && !self.leaving.contains(&base) {
            self.settled.insert(base);
            return true;
        }
        let is_admitted = !self.settled.contains(&oid);
        if is_admitted {
            self.leaving.insert(oid);
        }
        is_admitted
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    /// Objects of the response. Higher numbers stand for objects of the client.
    const SENT: u8 = 24;

    fn oid(number: u8) -> ObjectId {
        ObjectId::from([number; 20])
    }

    /// Write the objects in parts of `part`, and return them in the order of the response
    /// with the bases that they keep.
    fn written(
        order: &[u8],
        part: usize,
        links: &HashMap<ObjectId, ObjectId>,
    ) -> Vec<(ObjectId, Option<ObjectId>)> {
        let selected = (0..SENT).map(oid).collect::<HashSet<_>>();
        let mut deltas = DeltaOrder::default();
        let mut written = Vec::new();
        for part in order.chunks(part) {
            let part = part.iter().copied().map(oid).collect::<Vec<_>>();
            let bases = part.iter().map(|oid| links.get(oid).copied());
            let mut bases = bases.collect::<Vec<_>>();
            let order = deltas.arrange(&part, &mut bases, &selected);
            written.extend(order.into_iter().map(|at| (part[at], bases[at])));
        }
        written
    }

    proptest! {
        #[test]
        fn no_delta_stands_before_a_base_whose_chain_leaves_the_response(
            // Each object builds on a lower one or on one of the client.
            links in prop::collection::vec(prop::option::of(0..2 * SENT), usize::from(SENT)),
            order in Just((0..SENT).collect::<Vec<_>>()).prop_shuffle(),
            part in 1..=usize::from(SENT),
        ) {
            let links = (0..SENT).zip(links).filter_map(|(number, base)| {
                let base = base.filter(|base| *base < number || *base >= SENT)?;
                Some((oid(number), oid(base)))
            });
            let links = links.collect::<HashMap<_, _>>();
            let written = written(&order, part, &links);

            let positions = written.iter().enumerate().map(|(at, (oid, _))| (*oid, at));
            let positions = positions.collect::<HashMap<_, _>>();
            prop_assert_eq!(positions.len(), usize::from(SENT));
            prop_assert_eq!(written.len(), positions.len());
            let kept = written.iter().filter_map(|(oid, base)| Some((*oid, (*base)?)));
            let kept = kept.collect::<HashMap<_, _>>();
            for (delta, base) in &kept {
                let mut chain = successors(Some(*base), |oid| kept.get(oid).copied());
                let leaves = chain.any(|oid| !positions.contains_key(&oid));
                if leaves && let Some(at) = positions.get(base) {
                    prop_assert!(*at < positions[delta]);
                }
            }
            if part == usize::from(SENT) {
                // One part can always be ordered.
                prop_assert_eq!(kept, links);
            }
        }
    }

    #[test]
    fn an_object_goes_out_whole_only_if_a_part_before_it_builds_on_it() {
        const CLIENT: u8 = SENT;
        let links = [(0, 1), (1, 2), (2, CLIENT), (3, 2), (4, CLIENT), (5, 4)];
        let links = links.map(|(delta, base)| (oid(delta), oid(base)));
        let links = HashMap::from(links);
        for (part, expected, whole) in [
            (6, [2, 1, 0, 3, 4, 5], None),
            (2, [1, 0, 2, 3, 4, 5], Some(2)),
        ] {
            let expected = expected.map(|number| {
                let base = links.get(&oid(number)).copied();
                (oid(number), base.filter(|_| Some(number) != whole))
            });
            let written = written(&[0, 1, 2, 3, 5, 4], part, &links);
            assert_eq!(written, expected);
        }
    }
}
