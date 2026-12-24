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
                    union.add(oid, Encoding { source, base });
                }
                stored.insert((source, oid), base);
                let shortest = alone.entry(oid).or_insert(depth);
                *shortest = depth.min(*shortest);
                before.push((oid, depth));
            }
        }
        let [union, same] = unions;
        let later = union.later_sources().expect("closed sources have no cycles");
        prop_assert_eq!(&later, &same.later_sources().unwrap());
        for (oid, depth) in alone {
            let mut chain = 0;
            let mut current = oid;
            loop {
                let source = later.get(&current).unwrap_or(&union.first[&current].source);
                let Some(base) = stored[&(*source, current)] else {
                    break;
                };
                chain += 1;
                prop_assert!(chain <= depth.max(UNION_DEPTH), "{oid} has a longer chain");
                current = base;
            }
        }
    }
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
    let error =
        crate::repack::concatenate_complete_pack_inventory(&sources, root.path()).unwrap_err();
    assert!(matches!(
        error,
        RepackError::SourceIntegrity { pack_id, reason }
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
        Header::RefDelta {
            base_id: gix_hash::ObjectId::from([2; 20]),
        },
    ] {
        assert!(
            closed_header(
                &source,
                std::slice::from_ref(&location),
                &[location.oid],
                &location,
                header,
            )
            .is_err(),
            "unproven local base accepted: {header:?}"
        );
    }
}
