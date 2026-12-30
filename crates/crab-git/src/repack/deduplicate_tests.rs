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
        let suppliers = union.suppliers().expect("closed sources have no cycles");
        prop_assert_eq!(&suppliers, &same.suppliers().unwrap());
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
        let suppliers = union.suppliers();
        prop_assert_eq!(suppliers.is_some(), readable == held);
        if let Some(suppliers) = suppliers {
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
