use std::collections::BTreeMap;
use std::process::Command;
use std::sync::atomic::AtomicBool;

use gix_object::Kind;

use super::*;
use crate::incoming_pack::{IncomingPack, PreparedPack, ReceiveLimits, object_id};

const LIMIT: u64 = 1024 * 1024;

fn received(objects: &[(Kind, Vec<u8>)]) -> IncomingPack {
    IncomingPack::from_generated_objects(
        objects.iter().cloned(),
        &std::env::temp_dir(),
        ReceiveLimits {
            max_pack_bytes: LIMIT,
            max_objects: 16,
            max_object_bytes: LIMIT as usize,
            max_inflated_bytes: LIMIT,
            max_delta_depth: 8,
        },
        || false,
    )
    .unwrap()
}

fn whole(objects: &[(Kind, Vec<u8>)]) -> PreparedPack {
    received(objects)
        .prepare(&std::env::temp_dir(), LIMIT, &AtomicBool::new(false))
        .unwrap()
        .unwrap()
}

/// The parts of a [`JoinSource`], which tests can damage.
#[derive(Clone)]
struct Parts {
    git_checksum: String,
    object_count: u64,
    pack: Bytes,
    index: Bytes,
    reverse_index: Bytes,
    kinds: Bytes,
}

impl Parts {
    fn of(pack: &PreparedPack) -> Self {
        Self {
            git_checksum: pack.git_sha1().to_string(),
            object_count: u64::from(pack.object_count()),
            pack: pack.body().read().unwrap(),
            index: pack.index().clone(),
            reverse_index: pack.reverse_index().clone(),
            kinds: pack.kinds().clone(),
        }
    }

    fn source(&self) -> JoinSource<'_> {
        JoinSource {
            id: "source",
            git_checksum: &self.git_checksum,
            object_count: self.object_count,
            pack: &self.pack,
            index: &self.index,
            reverse_index: &self.reverse_index,
            kinds: &self.kinds,
        }
    }
}

fn blob(text: &str) -> (Kind, Vec<u8>) {
    (Kind::Blob, text.as_bytes().to_vec())
}

#[test]
fn a_joined_pack_holds_every_object_once_and_git_indexes_it_alike() {
    let packs = [
        vec![blob("first"), blob("shared"), (Kind::Tree, Vec::new())],
        vec![blob("shared"), blob("second")],
        vec![blob("third"), (Kind::Tree, Vec::new())],
    ];
    let mut join = PackJoin::default();
    for pack in &packs {
        assert!(join.add(&Parts::of(&whole(pack)).source()).unwrap());
    }
    let joined = join.finish().unwrap().unwrap();

    let expected = packs
        .iter()
        .flatten()
        .map(|(kind, bytes)| (object_id(*kind, bytes), *kind))
        .collect::<BTreeMap<_, _>>();
    let locations =
        PackLocationIter::from_bytes(joined.index.clone(), joined.reverse_index.clone(), {
            joined.pack.len() as u64
        })
        .unwrap();
    assert_eq!(joined.object_count, expected.len() as u64);
    let checksum = locations.pack_checksum();
    let kinds =
        decode_pack_kind_metadata_records(&joined.kinds, checksum, joined.object_count).unwrap();
    let listed = locations
        .zip(kinds)
        .map(|(location, (kind, _))| (location.unwrap().oid, kind))
        .collect::<BTreeMap<_, _>>();
    assert_eq!(listed, expected);
    assert_eq!(joined.identity.git_sha1.as_slice(), checksum.as_bytes());
    assert_eq!(
        joined.identity.content_hash,
        *blake3::hash(&joined.pack).as_bytes()
    );

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("joined.pack");
    std::fs::write(&path, &joined.pack).unwrap();
    let status = Command::new("git")
        .args(["index-pack", "--rev-index"])
        .arg(&path)
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(
        std::fs::read(path.with_extension("idx")).unwrap(),
        joined.index
    );
    assert_eq!(
        std::fs::read(path.with_extension("rev")).unwrap(),
        joined.reverse_index
    );
}

#[test]
fn a_pack_with_a_delta_is_left_out() {
    let base = (Kind::Blob, vec![7; 4096]);
    let mut changed = base.1.clone();
    changed[2048] ^= 1;
    let changed = (Kind::Blob, changed);
    let delta = received(&[base.clone(), changed.clone()])
        .prepare_with_delta_bases(
            &std::env::temp_dir(),
            LIMIT,
            &AtomicBool::new(false),
            &BTreeMap::from([(object_id(changed.0, &changed.1), object_id(base.0, &base.1))]),
            1,
            LIMIT as usize,
        )
        .unwrap()
        .unwrap();
    let kept = whole(&[blob("kept")]);

    let mut join = PackJoin::default();
    assert!(!join.add(&Parts::of(&delta).source()).unwrap());
    assert!(join.add(&Parts::of(&kept).source()).unwrap());
    let joined = join.finish().unwrap().unwrap();
    assert_eq!(joined.pack, kept.body().read().unwrap());
    assert!(PackJoin::default().finish().unwrap().is_none());
}

#[test]
fn a_damaged_pack_is_refused() {
    let intact = Parts::of(&whole(&[blob("one"), blob("two")]));
    let flip = |bytes: &Bytes, position: usize| {
        let mut bytes = bytes.to_vec();
        bytes[position] ^= 1;
        Bytes::from(bytes)
    };
    let reseal = |bytes: Bytes| {
        let mut bytes = bytes.to_vec();
        let content = bytes.len() - CHECKSUM_LEN;
        let checksum = Sha1::digest(&bytes[..content]);
        bytes[content..].copy_from_slice(&checksum);
        Bytes::from(bytes)
    };
    let checksum = gix_hash::ObjectId::from_hex(intact.git_checksum.as_bytes()).unwrap();
    let first_crc = 8 + 256 * 4 + 2 * CHECKSUM_LEN;
    let damaged = [
        (
            "pack checksum does not match its index",
            Parts {
                pack: flip(&intact.pack, HEADER_LEN + 2),
                ..intact.clone()
            },
        ),
        (
            "pack descriptor does not match its index",
            Parts {
                object_count: 3,
                ..intact.clone()
            },
        ),
        (
            "pack descriptor does not match its index",
            Parts {
                git_checksum: "0".repeat(40),
                ..intact.clone()
            },
        ),
        (
            "pack entry does not match its index",
            Parts {
                index: reseal(flip(&intact.index, first_crc)),
                ..intact.clone()
            },
        ),
        (
            "pack entry does not match its index",
            Parts {
                kinds: encode_pack_kind_metadata(checksum, &[Kind::Blob, Kind::Tree])
                    .unwrap()
                    .into(),
                ..intact.clone()
            },
        ),
    ];
    for (expected, parts) in damaged {
        let error = PackJoin::default().add(&parts.source()).unwrap_err();
        assert!(
            matches!(&error, RepackError::SourceIntegrity { pack_id, reason }
                if pack_id == "source" && reason == expected),
            "{expected}: {error}"
        );
    }
    let unsealed = Parts {
        index: flip(&intact.index, first_crc),
        ..intact.clone()
    };
    assert!(matches!(
        PackJoin::default().add(&unsealed.source()),
        Err(RepackError::Locator { .. })
    ));
    assert!(PackJoin::default().add(&intact.source()).unwrap());
}
