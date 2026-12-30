use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::AtomicBool;

use proptest::prelude::*;

use crate::incoming_pack::{IncomingPack, PreparedPack, ReceiveLimits};

use super::*;

fn source(pack: &PreparedPack, directory: &Path) -> RepackSource {
    let path = pack.write_files(directory);
    RepackSource {
        canonical_id: pack.content_hash().to_hex().to_string(),
        index_path: path.with_extension("idx"),
        reverse_index_path: path.with_extension("rev"),
        path,
        size: pack.size(),
        object_count: u64::from(pack.object_count()),
        verified_identity: None,
    }
}

/// Lists of objects. A delta tells how many places before it its base stands.
fn closed_sources() -> impl Strategy<Value = Vec<Vec<(u8, Option<usize>)>>> {
    let base = prop::option::weighted(0.95, 0..3_usize);
    prop::collection::vec(prop::collection::vec((0..60_u8, base), 1..20), 1..12)
}

proptest! {
    #[test]
    fn a_union_chains_few_deltas_and_every_chain_ends(sources in closed_sources()) {
        let mut unions = [Union::default(), Union::default()];
        let mut stored = HashMap::new();
        // The length of the shortest chain that a single source has for an object.
        let mut alone = HashMap::new();
        for (source, objects) in sources.iter().enumerate() {
            let mut before = Vec::<(ObjectId, u32)>::new();
            for (object, back) in objects {
                let oid = ObjectId::from([*object; 20]);
                if before.iter().any(|(other, _)| *other == oid) {
                    continue;
                }
                let base = back.and_then(|back| before.iter().rev().nth(back)).copied();
                let depth = base.map_or(0, |(_, depth)| depth + 1);
                let base = base.map(|(base, _)| base);
                for union in &mut unions {
                    union.add(oid, source, base);
                }
                stored.insert((source, oid), base);
                let shortest = alone.entry(oid).or_insert(depth);
                *shortest = depth.min(*shortest);
                before.push((oid, depth));
            }
        }
        let [union, same] = unions;
        let suppliers = union.suppliers(Use::Store).expect("closed sources have no cycles");
        prop_assert_eq!(&suppliers, &same.suppliers(Use::Store).unwrap());
        for (oid, depth) in alone {
            let mut chain = 0;
            let mut current = oid;
            loop {
                let Some(base) = stored[&(chosen(&union, &suppliers, &current), current)] else {
                    break;
                };
                chain += 1;
                prop_assert!(chain <= depth.max(UNION_DEPTH), "{oid} has a longer chain");
                current = base;
            }
        }
    }

    #[test]
    fn a_union_leaves_every_circle_that_has_a_way_out(sources in thin_sources()) {
        let mut union = Union::default();
        let mut stored = HashMap::new();
        for (source, objects) in sources.iter().enumerate() {
            for (object, base) in objects {
                let oid = ObjectId::from([*object; 20]);
                // A pack has one entry for each object.
                if !stored.contains_key(&(source, oid)) {
                    let base = base.map(|base| ObjectId::from([base; 20]));
                    stored.insert((source, oid), base);
                    union.add(oid, source, base);
                }
            }
        }
        let held = stored.keys().map(|(_, oid)| *oid).collect::<HashSet<_>>();
        let mut readable = HashSet::new();
        loop {
            let found = stored.iter().filter(|(_, base)| {
                base.is_none_or(|base| !held.contains(&base) || readable.contains(&base))
            });
            let found = found.map(|((_, oid), _)| *oid).collect::<HashSet<_>>();
            if found == readable {
                break;
            }
            readable = found;
        }
        let suppliers = union.suppliers(Use::Install);
        prop_assert_eq!(suppliers.is_ok(), readable == held);
        if let Ok(suppliers) = suppliers {
            for oid in &held {
                let mut current = *oid;
                let mut links = 0;
                while let Some(base) = stored[&(chosen(&union, &suppliers, &current), current)]
                    && held.contains(&base)
                {
                    links += 1;
                    prop_assert!(links < held.len(), "the deltas of {oid} form a circle");
                    current = base;
                }
            }
        }
    }

    #[test]
    fn a_stored_union_lengthens_no_chain(sources in thin_sources(), bases in 0..6_usize) {
        let oid = |object| ObjectId::from([object; 20]);
        let sources = sources.into_iter().map(|objects| {
            // A pack has one entry for each object.
            let objects = objects.into_iter().rev();
            objects.map(|(object, base)| (oid(object), base.map(oid))).collect()
        });
        let sources = sources.collect::<Vec<Stored>>();
        let stored = merged(&sources, bases);
        let outside = stored.values().flatten().filter(|base| !stored.contains_key(*base));
        prop_assert!(outside.collect::<HashSet<_>>().len() <= bases);
        for (oid, base) in &stored {
            let length = chain(&stored, *oid);
            prop_assert!(length.is_some(), "the deltas of {oid} form a circle");
            let length = length.unwrap();
            let holders = sources.iter().filter(|source| source.contains_key(oid));
            let ended = holders.clone().filter_map(|source| chain(source, *oid));
            let ended = ended.filter(|length| !length.leaves).min();
            if let Some(ended) = ended {
                prop_assert!(length <= ended.max(Length::SHORT), "{oid} has a longer chain");
            } else if length.leaves {
                let mut bases = holders.map(|source| source[oid]);
                prop_assert!(bases.all(|other| other == *base), "{oid} lost a way to read it");
            }
        }
    }
}

/// The objects of a source, each with the base of its delta.
type Stored = BTreeMap<ObjectId, Option<ObjectId>>;

/// Merges sources as the repository does, and so stores some objects in full.
fn merged(sources: &[Stored], outside_bases: usize) -> Stored {
    let whole = union_of(sources).needs_whole(outside_bases);
    let whole = whole.into_iter().map(|oid| (oid, None)).collect();
    let sources = [sources, &[whole]].concat();
    let union = union_of(&sources);
    let suppliers = union.suppliers(Use::Store).expect("one more source is enough");
    let objects = union.objects().into_iter();
    let objects = objects.map(|oid| (oid, sources[chosen(&union, &suppliers, &oid)][&oid]));
    objects.collect()
}

fn union_of(sources: &[Stored]) -> Union {
    let mut union = Union::default();
    for (position, source) in sources.iter().enumerate() {
        for (oid, base) in source {
            union.add(*oid, position, *base);
        }
    }
    union
}

/// Follows the deltas of an object within one source, unless they form a circle.
fn chain(source: &Stored, mut oid: ObjectId) -> Option<Length> {
    let mut length = Length::FULL;
    while let Some(base) = source.get(&oid) {
        let Some(base) = base else {
            return Some(length);
        };
        length = length.extended();
        if length.deltas as usize > source.len() {
            return None;
        }
        oid = *base;
    }
    length.leaves = true;
    Some(length)
}

/// How many deltas each object takes to read, if a reader finds its best copies.
fn reads(sources: &[Stored]) -> HashMap<ObjectId, u32> {
    let mut reads = HashMap::<ObjectId, u32>::new();
    let mut is_changed = true;
    while is_changed {
        is_changed = false;
        for (oid, base) in sources.iter().flatten() {
            let length = match base {
                Some(base) => reads.get(base).map(|length| length + 1),
                None => Some(0),
            };
            if let Some(length) = length
                && reads.get(oid).is_none_or(|known| length < *known)
            {
                reads.insert(*oid, length);
                is_changed = true;
            }
        }
    }
    reads
}

/// The names of the versions of one file.
fn version(number: u32) -> ObjectId {
    let mut name = [0; 20];
    name[..4].copy_from_slice(&number.to_be_bytes());
    ObjectId::from(name)
}

#[test]
fn chains_stay_short_when_merges_run_beside_pushes() {
    let mut sources = vec![Stored::from([(version(0), None)])];
    for newest in 1..=400 {
        // A push stores a delta of the version before it, and a full copy of that one if
        // it takes many deltas already.
        let base = version(newest - 1);
        let mut push = Stored::from([(version(newest), Some(base))]);
        if reads(&sources)[&base] + 1 >= UNION_DEPTH {
            push.insert(base, None);
        }
        sources.push(push);
        // The two newest ones arrived while a merge was running.
        if newest % 4 == 0 {
            let end = sources.len() - 2;
            let group = end.saturating_sub(4)..end;
            let stored = merged(&sources[group.clone()], usize::MAX);
            sources.splice(group, [stored]);
        }
    }
    let longest = reads(&sources).into_values().max();
    assert!(longest <= Some(UNION_DEPTH), "{longest:?} deltas");
}

#[test]
fn a_stored_union_ends_chains_that_are_too_long() {
    let sources = (0..200_u32).map(|number| {
        let base = number.checked_sub(1);
        Stored::from([(version(number), base.map(version))])
    });
    let stored = merged(&sources.collect::<Vec<_>>(), usize::MAX);
    let chains = stored.keys().filter_map(|oid| chain(&stored, *oid));
    let longest = chains.map(|length| length.deltas).max();
    assert_eq!(longest, Some(MAX_KEPT_DEPTH));
}

/// Lists of objects, some of them as deltas of objects that any source or none holds.
fn thin_sources() -> impl Strategy<Value = Vec<Vec<(u8, Option<u8>)>>> {
    let base = prop::option::weighted(0.8, 0..12_u8);
    prop::collection::vec(prop::collection::vec((0..10_u8, base), 1..6), 1..8)
}

/// The source from which a union takes an object.
fn chosen(union: &Union, suppliers: &Suppliers, oid: &ObjectId) -> usize {
    let first = union.first[oid].source;
    suppliers.get(oid).map_or(first, |source| source.unwrap())
}

#[test]
fn overlapping_union_checks_crc_even_for_discarded_entries() {
    let root = tempfile::tempdir().unwrap();
    let limits = ReceiveLimits {
        max_pack_bytes: 4096,
        max_objects: 4,
        max_object_bytes: 1024,
        max_inflated_bytes: 4096,
        max_delta_depth: 8,
    };
    let repeated = b"repeated blob".to_vec();
    let repeated_oid = crate::incoming_pack::object_id(gix_object::Kind::Blob, &repeated);
    let packs = [vec![repeated.clone()], vec![repeated, b"new blob".to_vec()]].map(|objects| {
        IncomingPack::from_generated_objects(
            objects
                .into_iter()
                .map(|bytes| (gix_object::Kind::Blob, bytes)),
            root.path(),
            limits,
            || false,
        )
        .unwrap()
        .prepare(root.path(), 4096, &AtomicBool::new(false))
        .unwrap()
        .unwrap()
    });
    let sources = packs.each_ref().map(|pack| source(pack, root.path()));
    let locations = PackLocationIter::open(
        &sources[1].index_path,
        &sources[1].reverse_index_path,
        sources[1].size,
    )
    .unwrap();
    let position = locations
        .sorted_object_ids()
        .position(|oid| oid == repeated_oid)
        .unwrap();
    let mut index = std::fs::read(&sources[1].index_path).unwrap();
    let crc_start = 8 + 256 * 4 + locations.object_count() as usize * 20;
    index[crc_start + position * 4] ^= 1;
    let checksum_start = index.len() - 20;
    let checksum = Sha1::digest(&index[..checksum_start]);
    index[checksum_start..].copy_from_slice(&checksum);
    std::fs::write(&sources[1].index_path, index).unwrap();
    let output = root.path().join("joined.pack");
    let joined = crate::repack::concatenate_sources(&sources, &Suppliers::new(), &output);
    assert!(matches!(
        joined.err(),
        Some(RepackError::SourceIntegrity { pack_id, reason })
            if pack_id == sources[1].canonical_id
                && reason == "entry CRC does not match its committed index"
    ));
}

#[test]
fn overlapping_union_requires_indexed_local_delta_bases() {
    let source = RepackSource {
        canonical_id: "unused".to_owned(),
        path: "unused.pack".into(),
        index_path: "unused.idx".into(),
        reverse_index_path: "unused.rev".into(),
        size: 100,
        object_count: 1,
        verified_identity: None,
    };
    let location = PackObjectLocation {
        oid: gix_hash::ObjectId::from([1; 20]),
        pack_offset: 20,
        entry_len: 60,
        crc32: 0,
    };
    for header in [
        Header::OfsDelta { base_distance: 0 },
        Header::OfsDelta { base_distance: 21 },
        Header::OfsDelta { base_distance: 8 },
    ] {
        let locations = std::slice::from_ref(&location);
        assert!(
            relocated_header(&source, locations, &location, header).is_err(),
            "unproven local base accepted: {header:?}"
        );
    }
}
