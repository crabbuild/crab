use std::sync::atomic::AtomicBool;

use crate::incoming_pack::{IncomingPack, PreparedPack, ReceiveLimits};

use super::*;

fn source(pack: &PreparedPack) -> RepackSource {
    RepackSource {
        canonical_id: pack.content_hash().to_hex().to_string(),
        path: pack.pack_path().to_owned(),
        index_path: pack.index_path().to_owned(),
        reverse_index_path: pack.reverse_path().to_owned(),
        size: pack.size(),
        object_count: u64::from(pack.object_count()),
        verified_identity: None,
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
    let sources = packs.each_ref().map(source);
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
    let error = crate::repack::concatenate_complete_pack_inventory(&sources).unwrap_err();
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
