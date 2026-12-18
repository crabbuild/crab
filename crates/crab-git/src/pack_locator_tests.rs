use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use sha1::{Digest, Sha1};

use super::{
    KIND_METADATA_EXTERNAL_ENTRY_LEN, KIND_METADATA_TRAILER_LEN, PackLocationIter,
    PackLocatorError, decode_pack_kind_metadata, decode_pack_kind_metadata_external_bases,
    decode_pack_kind_metadata_with_external_deltas, encode_pack_kind_metadata,
    encode_pack_kind_metadata_with_external_deltas, max_pack_index_size,
    max_pack_kind_metadata_external_bases, max_pack_kind_metadata_size, pack_kind_metadata_size,
    pack_reverse_index_size, write_pack_reverse_index,
};

struct PackFixture {
    _temp: tempfile::TempDir,
    pack: PathBuf,
    idx: PathBuf,
    rev: PathBuf,
}

impl PackFixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().expect("temporary pack fixture");
        let git_dir = temp.path().join("repo.git");
        git(&["init", "--bare", path_str(&git_dir)], None);
        let first = hash_object(&git_dir, b"first object\n");
        let second = hash_object(&git_dir, b"second object with more bytes\n");
        let third = hash_object(
            &git_dir,
            b"third object with still more bytes than second\n",
        );
        let object_list = format!("{first}\n{second}\n{third}\n");
        let base = temp.path().join("fixture");
        let output = git(
            &[
                "--git-dir",
                path_str(&git_dir),
                "pack-objects",
                "--index-version=2",
                path_str(&base),
            ],
            Some(object_list.as_bytes()),
        );
        let pack_hash = String::from_utf8(output)
            .expect("pack hash is UTF-8")
            .trim()
            .to_owned();
        let pack = temp.path().join(format!("fixture-{pack_hash}.pack"));
        let idx = temp.path().join("fixture.idx");
        git(&["index-pack", "-o", path_str(&idx), path_str(&pack)], None);
        let rev = idx.with_extension("rev");
        write_pack_reverse_index(&idx, &rev).expect("write reverse index");
        assert!(pack.exists());
        assert!(idx.exists());
        assert!(rev.exists());
        Self {
            _temp: temp,
            pack,
            idx,
            rev,
        }
    }

    fn pack_len(&self) -> u64 {
        fs::metadata(&self.pack).expect("pack metadata").len()
    }
}

fn path_str(path: &Path) -> &str {
    path.to_str().expect("test paths are UTF-8")
}

fn git(args: &[&str], stdin: Option<&[u8]>) -> Vec<u8> {
    let mut child = Command::new("git")
        .args(args)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn git");
    if let Some(input) = stdin {
        child
            .stdin
            .take()
            .expect("piped stdin")
            .write_all(input)
            .expect("write git stdin");
    }
    let output = child.wait_with_output().expect("wait for git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

fn hash_object(git_dir: &Path, bytes: &[u8]) -> String {
    String::from_utf8(git(
        &[
            "--git-dir",
            path_str(git_dir),
            "hash-object",
            "-w",
            "--stdin",
        ],
        Some(bytes),
    ))
    .expect("object hash is UTF-8")
    .trim()
    .to_owned()
}

#[test]
fn streamed_locations_cover_the_pack_data_region() {
    let fixture = PackFixture::new();
    let locations = PackLocationIter::open(&fixture.idx, &fixture.rev, fixture.pack_len())
        .expect("open locations")
        .collect::<Result<Vec<_>, _>>()
        .expect("stream locations");

    assert_eq!(locations.len(), 3);
    assert!(
        locations
            .windows(2)
            .all(|pair| { pair[0].pack_offset + pair[0].entry_len == pair[1].pack_offset })
    );
    let last = locations.last().expect("last location");
    assert_eq!(last.pack_offset + last.entry_len, fixture.pack_len() - 20);
}

#[test]
fn sorted_index_oids_match_without_reordering_pack_locations() {
    let fixture = PackFixture::new();
    let mut locations = PackLocationIter::open(&fixture.idx, &fixture.rev, fixture.pack_len())
        .expect("open locations");
    let mut expected = locations
        .by_ref()
        .map(|location| location.expect("stream location").oid)
        .collect::<Vec<_>>();
    expected.sort_unstable();

    assert!(locations.matches_sorted_object_ids(&expected));
    expected.swap(0, 1);
    assert!(!locations.matches_sorted_object_ids(&expected));
}

#[test]
fn generated_reverse_index_is_standard_and_verified() {
    let fixture = PackFixture::new();
    let generated = fixture.rev.with_file_name("generated.rev");

    write_pack_reverse_index(&fixture.idx, &generated).expect("write reverse index");
    let generated_locations = PackLocationIter::open(&fixture.idx, &generated, fixture.pack_len())
        .expect("open generated reverse index")
        .collect::<Result<Vec<_>, _>>()
        .expect("stream generated locations");
    let git_locations = PackLocationIter::open(&fixture.idx, &fixture.rev, fixture.pack_len())
        .expect("open git reverse index")
        .collect::<Result<Vec<_>, _>>()
        .expect("stream git locations");
    assert_eq!(generated_locations, git_locations);
}

#[test]
fn pack_kind_metadata_round_trips_in_pack_offset_order() {
    let fixture = PackFixture::new();
    let locations = PackLocationIter::open(&fixture.idx, &fixture.rev, fixture.pack_len())
        .expect("open locations");
    let bytes = encode_pack_kind_metadata(
        locations.pack_checksum(),
        &[
            gix_object::Kind::Blob,
            gix_object::Kind::Tree,
            gix_object::Kind::Commit,
        ],
    )
    .expect("encode kind metadata");

    let compact =
        super::PackKinds::decode(bytes.clone().into(), locations.pack_checksum(), 3).unwrap();
    assert_eq!(compact.at(0), Some(gix_object::Kind::Blob));
    assert_eq!(compact.at(2), Some(gix_object::Kind::Commit));
    assert_eq!(compact.at(3), None);
    assert!(super::PackKinds::decode(bytes.clone().into(), locations.pack_checksum(), 2).is_err());
    let decoded = decode_pack_kind_metadata(&bytes, locations).expect("decode kind metadata");

    assert_eq!(decoded.len(), 3);
    assert_eq!(decoded[0].1, gix_object::Kind::Blob);
    assert_eq!(decoded[1].1, gix_object::Kind::Tree);
    assert_eq!(decoded[2].1, gix_object::Kind::Commit);
    assert_eq!(pack_kind_metadata_size(3), Some(bytes.len() as u64));
}

#[test]
fn pack_kind_metadata_marks_external_delta_entries() {
    let fixture = PackFixture::new();
    let locations = PackLocationIter::open(&fixture.idx, &fixture.rev, fixture.pack_len())
        .expect("open locations");
    let bytes = encode_pack_kind_metadata_with_external_deltas(
        locations.pack_checksum(),
        &[
            (gix_object::Kind::Blob, None),
            (
                gix_object::Kind::Tree,
                Some(gix_hash::ObjectId::from([0x51; 20])),
            ),
            (gix_object::Kind::Commit, None),
        ],
    )
    .expect("encode kind metadata");

    let decoded = decode_pack_kind_metadata_with_external_deltas(&bytes, locations)
        .expect("decode kind metadata");

    assert_eq!(
        decoded
            .iter()
            .map(|(_, kind, external)| (*kind, *external))
            .collect::<Vec<_>>(),
        vec![
            (gix_object::Kind::Blob, None),
            (
                gix_object::Kind::Tree,
                Some(gix_hash::ObjectId::from([0x51; 20])),
            ),
            (gix_object::Kind::Commit, None),
        ]
    );
    assert!(bytes.len() as u64 <= max_pack_kind_metadata_size(3).unwrap());
}

#[test]
fn external_base_decoding_returns_sorted_bases_and_rejects_bad_positions() {
    let checksum = gix_hash::ObjectId::from([0x21; 20]);
    let base = |byte| gix_hash::ObjectId::from([byte; 20]);
    let v1 = encode_pack_kind_metadata(checksum, &[gix_object::Kind::Blob; 3]).unwrap();
    let v2 = encode_pack_kind_metadata_with_external_deltas(
        checksum,
        &[
            (gix_object::Kind::Blob, Some(base(0x51))),
            (gix_object::Kind::Tree, None),
            (gix_object::Kind::Blob, Some(base(0x52))),
        ],
    )
    .unwrap();
    // Rewrite the second record's position, then re-seal the sidecar so
    // only the position check can reject it.
    let reposition = |position: u64| {
        let mut bytes = v2.clone();
        let digest_start = bytes.len() - KIND_METADATA_TRAILER_LEN;
        let record = digest_start - KIND_METADATA_EXTERNAL_ENTRY_LEN;
        bytes[record..record + 8].copy_from_slice(&position.to_le_bytes());
        let digest = blake3::hash(&bytes[..digest_start]);
        bytes[digest_start..].copy_from_slice(digest.as_bytes());
        bytes
    };
    for (name, bytes, expected) in [
        ("v1", v1.clone(), Some(vec![])),
        (
            "v2",
            v2.clone(),
            Some(vec![(0, base(0x51)), (2, base(0x52))]),
        ),
        (
            "unsorted",
            reposition(1),
            Some(vec![(0, base(0x51)), (1, base(0x52))]),
        ),
        ("duplicate", reposition(0), None),
        ("out of range", reposition(3), None),
    ] {
        let decoded = decode_pack_kind_metadata_external_bases(&bytes, checksum, 3).ok();
        assert_eq!(decoded, expected, "{name}");
    }
    assert_eq!(
        [&v1, &v2].map(|bytes| max_pack_kind_metadata_external_bases(bytes.len() as u64, 3)),
        [0, 2]
    );
}

#[test]
fn pack_sidecar_bounds_cover_valid_fixture_files_and_overflow_safely() {
    let fixture = PackFixture::new();
    let object_count = 3;
    assert_eq!(
        pack_reverse_index_size(object_count),
        Some(
            fs::metadata(&fixture.rev)
                .expect("reverse-index metadata")
                .len()
        )
    );
    assert!(
        fs::metadata(&fixture.idx)
            .expect("pack-index metadata")
            .len() as u64
            <= max_pack_index_size(object_count).expect("pack-index bound")
    );
    assert_eq!(max_pack_index_size(u64::MAX), None);
    assert_eq!(pack_reverse_index_size(u64::MAX), None);
    assert_eq!(pack_kind_metadata_size(u64::MAX), None);
    assert_eq!(max_pack_kind_metadata_size(u64::MAX), None);
}

#[test]
fn pack_kind_metadata_rejects_tampering() {
    let fixture = PackFixture::new();
    let locations = PackLocationIter::open(&fixture.idx, &fixture.rev, fixture.pack_len())
        .expect("open locations");
    let mut bytes =
        encode_pack_kind_metadata(locations.pack_checksum(), &[gix_object::Kind::Blob; 3])
            .expect("encode kind metadata");
    let last = bytes.len() - 1;
    bytes[last] ^= 0xff;

    let error =
        decode_pack_kind_metadata(&bytes, locations).expect_err("tampered kind metadata must fail");

    assert!(matches!(
        error,
        PackLocatorError::InvalidKindMetadata { .. }
    ));
}

#[test]
fn pack_length_before_header_and_trailer_is_rejected() {
    let fixture = PackFixture::new();
    let error = PackLocationIter::open(&fixture.idx, &fixture.rev, 31)
        .err()
        .expect("short pack must fail");
    assert!(matches!(error, PackLocatorError::InvalidPackLength { .. }));
}

#[test]
fn reverse_duplicate_position_is_rejected_with_valid_checksum() {
    let fixture = PackFixture::new();
    let mut bytes = fs::read(&fixture.rev).expect("read rev");
    let duplicate = <[u8; 4]>::try_from(&bytes[12..16]).expect("reverse position");
    bytes[16..20].copy_from_slice(&duplicate);
    let checksum_start = bytes.len() - 20;
    let checksum = Sha1::digest(&bytes[..checksum_start]);
    bytes[checksum_start..].copy_from_slice(&checksum);
    let corrupt_rev = fixture.rev.with_file_name("duplicate.rev");
    fs::write(&corrupt_rev, bytes).expect("write corrupt rev");

    let error = PackLocationIter::open(&fixture.idx, &corrupt_rev, fixture.pack_len())
        .err()
        .expect("duplicate reverse position must fail");
    assert!(matches!(
        error,
        PackLocatorError::InvalidReverseIndex { .. }
    ));
}

#[test]
fn reverse_checksum_mismatch_is_rejected() {
    let fixture = PackFixture::new();
    let mut bytes = fs::read(&fixture.rev).expect("read rev");
    let last = bytes.len() - 1;
    bytes[last] ^= 0xff;
    let corrupt_rev = fixture.rev.with_file_name("checksum.rev");
    fs::write(&corrupt_rev, bytes).expect("write corrupt rev");

    let error = PackLocationIter::open(&fixture.idx, &corrupt_rev, fixture.pack_len())
        .err()
        .expect("corrupt reverse checksum must fail");
    assert!(matches!(
        error,
        PackLocatorError::ReverseIndexChecksum { .. }
    ));
}
