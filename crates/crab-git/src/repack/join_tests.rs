use std::collections::BTreeMap;
use std::io::Write as _;
use std::process::{Command, Stdio};
use std::sync::atomic::AtomicBool;

use gix_object::Kind;

use super::*;
use crate::incoming_pack::{
    ExternalDeltaBase, IncomingPack, PreparedPack, ReceiveLimits, object_id,
};
use crate::pack_locator::encode_pack_kind_metadata;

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

/// Contents that differ in few bytes.
fn versions<const COUNT: usize>() -> [Vec<u8>; COUNT] {
    std::array::from_fn(|version| {
        let mut bytes = vec![b'.'; 4096];
        bytes[version * 100] = b'!';
        bytes
    })
}

/// Pack blobs, each as a delta of the other content if there is one.
fn changed(blobs: &[(&Vec<u8>, Option<&Vec<u8>>)]) -> PreparedPack {
    let oid = |bytes: &Vec<u8>| object_id(Kind::Blob, bytes);
    let objects = blobs.iter().map(|(blob, _)| (Kind::Blob, blob.to_vec()));
    let deltas = blobs
        .iter()
        .filter_map(|(blob, base)| base.map(|base| (oid(blob), base)));
    let bases = deltas.clone().map(|(blob, base)| (blob, oid(base)));
    let outside = deltas.map(|(blob, base)| {
        let base = ExternalDeltaBase::new(oid(base), Kind::Blob, base.clone(), 0);
        (blob, base)
    });
    received(&objects.collect::<Vec<_>>())
        .prepare_with_external_delta_bases(
            &std::env::temp_dir(),
            LIMIT,
            &AtomicBool::new(false),
            &bases.collect(),
            &outside.collect(),
            8,
            LIMIT as usize,
        )
        .unwrap()
        .unwrap()
}

fn join(packs: &[PreparedPack]) -> Option<JoinedPack> {
    let packs = packs.iter().map(Parts::of).collect::<Vec<_>>();
    let sources = packs.iter().map(Parts::source).collect::<Vec<_>>();
    join_packs(&sources).unwrap()
}

/// Let Git install a pack in a repository that holds `known`, and read `blobs` there.
fn assert_git_reads(pack: &Bytes, known: Option<&Vec<u8>>, blobs: &[&Vec<u8>]) {
    let repository = tempfile::tempdir().unwrap();
    let git = |args: &[&str], input: &[u8]| {
        let mut child = Command::new("git")
            .arg("-C")
            .arg(repository.path())
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input).unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "git {args:?} failed");
        output.stdout
    };
    git(&["init", "--bare", "--quiet"], b"");
    let is_thin = known.map(|known| git(&["hash-object", "-w", "--stdin"], known));
    let install = ["index-pack", "--stdin", "--fix-thin"];
    git(&install[..2 + usize::from(is_thin.is_some())], pack);
    for blob in blobs {
        let oid = object_id(Kind::Blob, blob).to_string();
        assert_eq!(git(&["cat-file", "blob", &oid], b""), **blob);
    }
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
    let joined = join(&packs.each_ref().map(|pack| whole(pack))).unwrap();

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
fn joined_deltas_build_on_what_they_did_before() {
    let [outside, first, second, third, fourth, last] = versions();
    let joined = join(&[
        // What this one builds on follows in the next pack.
        changed(&[(&second, Some(&first))]),
        changed(&[(&first, Some(&outside))]),
        changed(&[(&third, None), (&fourth, Some(&third))]),
        // The third version is here again, and what builds on it stays without it.
        changed(&[(&third, Some(&second)), (&last, Some(&third))]),
    ])
    .unwrap();
    assert_eq!(joined.object_count, 5);
    let outside_oid = object_id(Kind::Blob, &outside);
    assert_eq!(joined.external_delta_bases, BTreeSet::from([outside_oid]));
    let blobs = [&first, &second, &third, &fourth, &last];
    assert_git_reads(&joined.pack, Some(&outside), &blobs);

    // A join checks that the sidecars of its packs match the entries.
    let parts = Parts {
        git_checksum: ObjectId::from(joined.identity.git_sha1).to_string(),
        object_count: joined.object_count,
        pack: joined.pack.clone(),
        index: joined.index.clone(),
        reverse_index: joined.reverse_index.clone(),
        kinds: joined.kinds.clone(),
    };
    let again = join_packs(&[parts.source()]).unwrap().unwrap();
    assert_eq!((again.pack, again.kinds), (joined.pack, joined.kinds));
    assert_eq!(again.external_delta_bases, joined.external_delta_bases);
}

#[test]
fn packs_that_build_on_each_other_need_a_way_out() {
    let [first, second] = versions();
    let circle = [
        changed(&[(&first, Some(&second))]),
        changed(&[(&second, Some(&first))]),
    ];
    assert!(join(&circle).is_none());

    let [one, other] = circle;
    let joined = join(&[one, other, changed(&[(&second, None)])]).unwrap();
    assert!(joined.external_delta_bases.is_empty());
    assert_git_reads(&joined.pack, None, &[&first, &second]);
    assert!(join(&[]).is_none());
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
    let kinds = |parts: &Parts, kinds: &[Kind]| {
        let checksum = ObjectId::from_hex(parts.git_checksum.as_bytes()).unwrap();
        Bytes::from(encode_pack_kind_metadata(checksum, kinds).unwrap())
    };
    let [outside, inside] = versions();
    let thin = Parts::of(&changed(&[(&inside, Some(&outside))]));
    let first_crc = 8 + 256 * 4 + 2 * CHECKSUM_LEN;
    let damaged = [
        (
            "pack checksum does not match its index",
            Parts {
                pack: flip(&intact.pack, 14),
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
            "entry CRC does not match its committed index",
            Parts {
                index: reseal(flip(&intact.index, first_crc)),
                ..intact.clone()
            },
        ),
        (
            "pack entry does not match its kind sidecar",
            Parts {
                kinds: kinds(&intact, &[Kind::Blob, Kind::Tree]),
                ..intact.clone()
            },
        ),
        (
            // Nobody would know that a read needs another pack.
            "pack entry does not match its kind sidecar",
            Parts {
                kinds: kinds(&thin, &[Kind::Blob]),
                ..thin
            },
        ),
    ];
    for (expected, parts) in damaged {
        let error = join_packs(&[parts.source()]).unwrap_err();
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
        join_packs(&[unsealed.source()]),
        Err(RepackError::Locator { .. })
    ));
    assert!(join_packs(&[intact.source()]).unwrap().is_some());
}
