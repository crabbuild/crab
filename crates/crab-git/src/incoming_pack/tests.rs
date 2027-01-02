use super::*;
use flate2::{Compression, write::ZlibEncoder};
use std::{
    io::Cursor,
    process::{Command, Stdio},
};

pub(super) fn limits() -> ReceiveLimits {
    ReceiveLimits {
        max_pack_bytes: 8 * 1024 * 1024,
        max_objects: 1000,
        max_object_bytes: 1024 * 1024,
        max_inflated_bytes: 16 * 1024 * 1024,
        max_delta_depth: 32,
    }
}

pub(super) fn checksum(mut bytes: Vec<u8>) -> Vec<u8> {
    let hash = Sha1::digest(&bytes);
    bytes.extend_from_slice(&hash);
    bytes
}

pub(super) fn pack(entries: &[(Header, Vec<u8>)]) -> Vec<u8> {
    let mut bytes = b"PACK\0\0\0\x02".to_vec();
    bytes.extend_from_slice(&(entries.len() as u32).to_be_bytes());
    for (header, data) in entries {
        header.write_to(data.len() as u64, &mut bytes).unwrap();
        let mut encoder = ZlibEncoder::new(&mut bytes, Compression::default());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap();
    }
    checksum(bytes)
}

/// The start of a delta between objects of these sizes.
fn delta_header(base: usize, result: usize) -> Vec<u8> {
    let mut program = Vec::new();
    for mut size in [base, result] {
        while size >= 0x80 {
            program.push(size as u8 | 0x80);
            size >>= 7;
        }
        program.push(size as u8);
    }
    program
}

/// A delta that takes nothing from its base.
pub(crate) fn rewrite(base: &[u8], result: &[u8]) -> Vec<u8> {
    let mut program = delta_header(base.len(), result.len());
    for bytes in result.chunks(0x7f) {
        program.push(bytes.len() as u8);
        program.extend(bytes);
    }
    program
}

/// A delta that adds one byte to its base.
pub(super) fn append(base: &[u8], byte: u8) -> Vec<u8> {
    let mut program = delta_header(base.len(), base.len() + 1);
    for start in (0..base.len()).step_by(0x8000) {
        let size = (base.len() - start).min(0x8000) as u16;
        program.push(0xbf);
        program.extend((start as u32).to_le_bytes());
        program.extend(size.to_le_bytes());
    }
    program.extend([1, byte]);
    program
}

pub(super) fn no_base(
    _: &ObjectId,
    _: &[ObjectId],
) -> std::result::Result<Option<StoredBase>, Box<dyn std::error::Error + Send + Sync>> {
    Ok(None)
}

/// A file of the repository. A pack that builds on it has to hold a copy.
fn blob(data: &[u8]) -> StoredBase {
    let data = data.to_vec();
    let kind = Kind::Blob;
    BaseObject { kind, data }.into()
}

fn entries(directory: &Path) -> usize {
    directory.read_dir().unwrap().count()
}

#[test]
fn a_prepared_pack_shares_quarantine_admission_and_failed_growth_releases_only_the_output() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    };

    struct Admission {
        held: Arc<AtomicU64>,
        capacity: Arc<AtomicU64>,
    }
    impl ScratchAdmission for Admission {
        fn resize(&self, bytes: u64) -> std::result::Result<(), ScratchError> {
            let capacity = self.capacity.load(Ordering::Relaxed);
            capacity.resize(bytes)?;
            self.held.store(bytes, Ordering::Relaxed);
            Ok(())
        }
    }
    let root = tempfile::tempdir().unwrap();
    let held = Arc::new(AtomicU64::new(0));
    let capacity = Arc::new(AtomicU64::new(u64::MAX));
    let space = ScratchSpace::new(
        root.path(),
        Admission {
            held: Arc::clone(&held),
            capacity: Arc::clone(&capacity),
        },
    )
    .on_disk();
    // The output needs a file of its own, because the pack repeats an object.
    let entry = (Header::Blob, vec![b'x'; 64 * 1024]);
    let wire = pack(&[entry.clone(), entry]);
    let incoming = quarantine(Cursor::new(wire), &space, limits(), || false, no_base).unwrap();
    let quarantine_bytes = held.load(Ordering::Relaxed);
    let cancelled = AtomicBool::new(false);
    let prepared = incoming
        .prepare(root.path(), limits().max_pack_bytes, &cancelled)
        .unwrap()
        .unwrap();
    let output_size = prepared.size();
    assert_eq!(held.load(Ordering::Relaxed), quarantine_bytes + output_size);
    assert_eq!(entries(root.path()), 2);
    drop(prepared);
    assert_eq!(held.load(Ordering::Relaxed), quarantine_bytes);

    // The verified quarantine and its reservation remain usable without the output.
    capacity.store(quarantine_bytes + output_size - 1, Ordering::Relaxed);
    let error = incoming
        .prepare(root.path(), limits().max_pack_bytes, &cancelled)
        .unwrap_err();
    assert!(
        matches!(error, PreparePackError::Io(ref source) if matches!(
            source.get_ref().and_then(|error| error.downcast_ref::<ScratchError>()),
            Some(ScratchError::Capacity { .. })
        ))
    );
    assert_eq!(held.load(Ordering::Relaxed), quarantine_bytes);
    assert_eq!(root.path().read_dir().unwrap().count(), 1);
    assert_eq!(
        incoming
            .read_object(&object_id(Kind::Blob, &vec![b'x'; 64 * 1024]))
            .unwrap()
            .unwrap()
            .data
            .len(),
        64 * 1024
    );
    cancelled.store(true, Ordering::Relaxed);
    assert!(matches!(
        incoming.prepare(root.path(), limits().max_pack_bytes, &cancelled),
        Err(PreparePackError::Cancelled)
    ));
    drop(incoming);
    assert_eq!(held.load(Ordering::Relaxed), 0);
    assert_eq!(root.path().read_dir().unwrap().count(), 0);
}

#[test]
fn generated_objects_retain_owned_bytes_with_identity_and_resource_bounds() {
    let temp = tempfile::tempdir().unwrap();
    let generated = IncomingPack::from_generated_objects(
        [
            (Kind::Blob, b"first".to_vec()),
            (Kind::Blob, b"second".to_vec()),
            (Kind::Blob, b"first".to_vec()),
        ],
        temp.path(),
        ReceiveLimits {
            max_objects: 2,
            max_inflated_bytes: 11,
            ..limits()
        },
        || false,
    )
    .unwrap();

    assert_eq!(generated.received_objects(), 2);
    assert_eq!(entries(temp.path()), 0);
    assert_eq!(
        generated
            .read_object(&object_id(Kind::Blob, b"second"))
            .unwrap()
            .unwrap()
            .data,
        b"second"
    );
    assert!(matches!(
        IncomingPack::from_generated_objects(
            [(Kind::Blob, vec![0; 1024 * 1024 + 1])],
            temp.path(),
            limits(),
            || false,
        ),
        Err(IncomingPackError::Limit("object size"))
    ));
    assert!(matches!(
        IncomingPack::from_generated_objects(
            [(Kind::Blob, Vec::new())],
            temp.path(),
            limits(),
            || true,
        ),
        Err(IncomingPackError::Cancelled)
    ));
    for (bound, expected) in [
        (
            ReceiveLimits {
                max_objects: 1,
                ..limits()
            },
            "object count",
        ),
        (
            ReceiveLimits {
                max_inflated_bytes: 10,
                ..limits()
            },
            "inflated bytes",
        ),
    ] {
        assert!(matches!(
            IncomingPack::from_generated_objects(
                [(Kind::Blob, b"first".to_vec()), (Kind::Blob, b"second".to_vec())],
                temp.path(),
                bound,
                || false,
            ),
            Err(IncomingPackError::Limit(actual)) if actual == expected
        ));
    }
    drop(generated);
    assert_eq!(temp.path().read_dir().unwrap().count(), 0);
}

#[test]
fn generated_and_quarantined_objects_produce_identical_artifacts() {
    use std::sync::atomic::AtomicBool;

    let temp = tempfile::tempdir().unwrap();
    let mut tree = b"100644 empty\0".to_vec();
    tree.extend_from_slice(object_id(Kind::Blob, b"").as_bytes());
    let objects = [
        (Kind::Blob, Vec::new()),
        (Kind::Blob, vec![b'x'; 128 * 1024]),
        (Kind::Tree, tree),
    ];
    let generated = [
        IncomingPack::from_generated_objects(objects.clone(), temp.path(), limits(), || false)
            .unwrap(),
        IncomingPack::from_verified_objects(
            objects
                .clone()
                .into_iter()
                .map(|(kind, data)| GeneratedObject::new(kind, data).unwrap()),
            temp.path(),
            limits(),
            || false,
        )
        .unwrap(),
    ];
    let entries = objects.map(|(kind, data)| {
        let header = match kind {
            Kind::Tree => Header::Tree,
            Kind::Blob => Header::Blob,
            _ => unreachable!(),
        };
        (header, data)
    });
    let quarantined = quarantine(
        // Its objects are written again, because one of them comes twice.
        Cursor::new(pack(&[&entries[..], &entries[..1]].concat())),
        &ScratchSpace::new(temp.path(), limits()),
        limits(),
        || false,
        no_base,
    )
    .unwrap();
    let cancelled = AtomicBool::new(false);
    let quarantined_pack = quarantined
        .prepare(temp.path(), limits().max_pack_bytes, &cancelled)
        .unwrap()
        .unwrap();
    for generated in generated {
        let generated_pack = generated
            .prepare(temp.path(), limits().max_pack_bytes, &cancelled)
            .unwrap()
            .unwrap();
        let artifacts = |pack: &PreparedPack| {
            [
                pack.body().read().unwrap(),
                pack.index().clone(),
                pack.reverse_index().clone(),
                pack.kinds().clone(),
            ]
        };
        assert_eq!(artifacts(&generated_pack), artifacts(&quarantined_pack));
        verify_prepared_artifacts_with_native_git(&generated, &generated_pack, temp.path());
    }
}

#[test]
fn generated_corruption_fails_full_and_delta_preparation_without_retaining_output() {
    use std::sync::atomic::AtomicBool;

    for (delta, corrupt_base, truncate) in [
        (false, false, false),
        (true, false, false),
        (true, true, false),
        (false, false, true),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let base = vec![b'x'; 4096];
        let mut target = base.clone();
        target[2000] = b'y';
        let base_oid = object_id(Kind::Blob, &base);
        let target_oid = object_id(Kind::Blob, &target);
        let mut generated = IncomingPack::from_verified_objects(
            [(Kind::Blob, base), (Kind::Blob, target)]
                .map(|(kind, data)| GeneratedObject::new(kind, data).unwrap()),
            temp.path(),
            limits(),
            || false,
        )
        .unwrap();
        let corrupt_oid = if corrupt_base { base_oid } else { target_oid };
        let Decoded::Generated(objects) = &mut generated.decoded else {
            panic!("generated objects stay in memory")
        };
        let bytes = objects.get_mut(&corrupt_oid).unwrap();
        let mut corrupt = bytes.to_vec();
        if truncate {
            corrupt.pop();
        } else {
            corrupt[0] ^= 1;
        }
        *bytes = corrupt.into();
        let bases = if delta {
            BTreeMap::from([(target_oid, base_oid)])
        } else {
            BTreeMap::new()
        };
        assert!(matches!(
            generated.prepare_with_delta_bases(
                temp.path(),
                limits().max_pack_bytes,
                &AtomicBool::new(false),
                &bases,
                8,
                limits().max_object_bytes
            ),
            Err(PreparePackError::Mismatch(_))
        ));
        assert_eq!(entries(temp.path()), 0);
    }
}

#[test]
fn staged_verification_needs_no_second_pack_and_releases_scratch() {
    let temp = tempfile::tempdir().unwrap();
    let body = b"hello";
    let mut file = Cursor::new(pack(&[(Header::Blob, body.to_vec())]));
    let expected = object_id(Kind::Blob, body);
    // Two five-byte spools fit, but another copy of the wire pack cannot.
    let space = ScratchSpace::new(temp.path(), 10);
    for _ in 0..2 {
        let hash = verify_staged(&mut file, &space, limits(), &[expected], || false).unwrap();
        assert_eq!(
            hash.as_bytes(),
            &file.get_ref()[file.get_ref().len() - 20..]
        );
    }
    let denied = ScratchSpace::new(temp.path(), 4);
    assert!(verify_staged(&mut file, &denied, limits(), &[expected], || false).is_err());
    assert_eq!(entries(temp.path()), 0);
}

#[test]
fn staged_verification_hashes_the_exact_body_once_even_on_short_reads() {
    struct Short {
        file: Cursor<Vec<u8>>,
        read: usize,
    }
    impl Seek for Short {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            self.file.seek(pos)
        }
    }
    impl Read for Short {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            let len = out.len().min(7);
            let n = self.file.read(&mut out[..len])?;
            self.read += n;
            Ok(n)
        }
    }
    let temp = tempfile::tempdir().unwrap();
    let data = vec![7; 128 * 1024];
    let ids = [object_id(Kind::Blob, &data), object_id(Kind::Tree, &[])];
    // Exactly one inflated spool fits. Reversing the selection is legal.
    let space = ScratchSpace::new(temp.path(), data.len() as u64);
    let bytes = pack(&[(Header::Tree, vec![]), (Header::Blob, data)]);
    let mut input = Short {
        file: Cursor::new(bytes),
        read: 0,
    };
    verify_staged(&mut input, &space, limits(), &ids, || false).unwrap();
    assert_eq!(input.read, input.file.get_ref().len());
    assert!(verify_staged(&mut input, &space, limits(), &[ids[0]; 2], || false).is_err());
    *input.file.get_mut().last_mut().unwrap() ^= 1;
    assert!(matches!(
        verify_staged(&mut input, &space, limits(), &ids, || false),
        Err(IncomingPackError::Invalid("pack checksum mismatch"))
    ));
}

#[test]
fn staged_spill_keeps_exact_ids_and_releases_scratch_after_failure() {
    let temp = tempfile::tempdir().unwrap();
    let space = ScratchSpace::new(temp.path(), 40 << 20);
    let mut budget = limits();
    budget.max_inflated_bytes = 17 << 20;
    let blobs: Vec<_> = (0..17).map(|i| (Header::Blob, vec![i; 1 << 20])).collect();
    let mut ids: Vec<_> = blobs
        .iter()
        .map(|(_, data)| object_id(Kind::Blob, data))
        .collect();
    let mut file = Cursor::new(pack(&blobs));
    verify_staged(&mut file, &space, budget, &ids, || false).unwrap();
    ids[16] = object_id(Kind::Blob, b"other");
    assert!(verify_staged(&mut file, &space, budget, &ids, || false).is_err());
    assert_eq!(entries(temp.path()), 0);
}

#[test]
fn staged_verification_requires_exact_unique_ids_and_charges_delta_results() {
    let temp = tempfile::tempdir().unwrap();
    let base = object_id(Kind::Blob, b"a");
    let tip = object_id(Kind::Blob, b"ab");
    let delta = append(b"a", b'b');
    let mut budget = limits();
    budget.max_inflated_bytes = delta.len() as u64 + 3;
    let mut file = Cursor::new(pack(&[
        (Header::RefDelta { base_id: base }, delta),
        (Header::Blob, b"a".to_vec()),
    ]));
    let space = ScratchSpace::new(temp.path(), limits());
    verify_staged(&mut file, &space, budget, &[base, tip], || false).unwrap();
    assert!(verify_staged(&mut file, &space, budget, &[base, base], || false).is_err());
    budget.max_inflated_bytes -= 1;
    assert!(matches!(
        verify_staged(&mut file, &space, budget, &[base, tip], || false),
        Err(IncomingPackError::Limit("total inflated bytes"))
    ));
}

#[test]
fn resolves_forward_ref_deltas_and_cleans_private_spools() {
    let temp = tempfile::tempdir().unwrap();
    let ref_delta = |base: &[u8], byte| {
        let base_id = object_id(Kind::Blob, base);
        (Header::RefDelta { base_id }, append(base, byte))
    };
    let base = (Header::Blob, b"abc".to_vec());
    // Two deltas wait for the full object, and one for a delta. One follows its base.
    let base_distance = (pack(std::slice::from_ref(&base)).len() - 12 - 20) as u64;
    let bytes = pack(&[
        ref_delta(b"abcd", b'f'),
        ref_delta(b"abc", b'd'),
        ref_delta(b"abc", b'e'),
        base,
        (Header::OfsDelta { base_distance }, append(b"abc", b'g')),
    ]);
    let accepted = quarantine(
        Cursor::new(bytes),
        &ScratchSpace::new(temp.path(), limits()).on_disk(),
        limits(),
        || false,
        |_, _| panic!("in-pack base should not be fetched"),
    )
    .unwrap();
    let objects: [&[u8]; 5] = [b"abc", b"abcd", b"abce", b"abcdf", b"abcg"];
    for object in objects {
        let oid = object_id(Kind::Blob, object);
        assert_eq!(accepted.read_object(&oid).unwrap().unwrap().data, object);
    }
    assert_eq!(accepted.objects().count(), objects.len());
    // One directory holds the client's pack, and one its objects.
    assert_eq!(entries(temp.path()), 2);
    drop(accepted);
    assert_eq!(entries(temp.path()), 0);
}

#[test]
fn resolves_thin_delta_and_verifies_external_base_identity() {
    let temp = tempfile::tempdir().unwrap();
    let oid = object_id(Kind::Blob, b"abc");
    let bytes = pack(&[(
        Header::RefDelta { base_id: oid },
        vec![3, 4, 0x90, 3, 1, b'd'],
    )]);
    let accepted = quarantine(
        Cursor::new(&bytes),
        &ScratchSpace::new(temp.path(), limits()),
        limits(),
        || false,
        |requested, _| {
            assert_eq!(*requested, oid);
            Ok(Some(blob(b"abc")))
        },
    )
    .unwrap();
    assert_eq!(
        accepted
            .read_object(&object_id(Kind::Blob, b"abcd"))
            .unwrap()
            .unwrap()
            .data,
        b"abcd"
    );
    assert!(matches!(
        quarantine(
            Cursor::new(bytes),
            &ScratchSpace::new(temp.path(), limits()),
            limits(),
            || false,
            |_, _| Ok(Some(blob(b"bad")))
        ),
        Err(IncomingPackError::Invalid(
            "external base identity mismatch"
        ))
    ));
}

#[test]
fn rejects_corrupt_truncated_extra_and_oversized_pack_data() {
    let temp = tempfile::tempdir().unwrap();
    let valid = pack(&[(Header::Blob, b"abcdef".to_vec())]);
    let mut corrupt = valid.clone();
    corrupt[13] ^= 1;
    let mut truncated = valid[..valid.len() - 22].to_vec();
    truncated = checksum(truncated);
    let mut extra = valid[..valid.len() - 20].to_vec();
    extra.extend_from_slice(b"extra");
    extra = checksum(extra);
    let mut wrong_count = valid[..valid.len() - 20].to_vec();
    wrong_count[11] = 0;
    wrong_count = checksum(wrong_count);
    let mut wrong_size = valid[..valid.len() - 20].to_vec();
    wrong_size[12] = 0x31;
    wrong_size = checksum(wrong_size);
    for (name, bytes) in [
        ("checksum", corrupt),
        ("zlib trailer", truncated),
        ("trailing bytes", extra),
        ("count", wrong_count),
        ("entry size", wrong_size),
    ] {
        assert!(
            quarantine(
                Cursor::new(bytes),
                &ScratchSpace::new(temp.path(), limits()),
                limits(),
                || false,
                no_base
            )
            .is_err(),
            "{name}"
        );
        assert_eq!(
            temp.path().read_dir().unwrap().count(),
            0,
            "cleanup: {name}"
        );
    }
    for constrained in [
        ReceiveLimits {
            max_pack_bytes: valid.len() as u64 - 1,
            ..limits()
        },
        ReceiveLimits {
            max_objects: 0,
            ..limits()
        },
        ReceiveLimits {
            max_object_bytes: 5,
            ..limits()
        },
        ReceiveLimits {
            max_inflated_bytes: 5,
            ..limits()
        },
    ] {
        assert!(matches!(
            quarantine(
                Cursor::new(&valid),
                &ScratchSpace::new(temp.path(), limits()),
                constrained,
                || false,
                no_base
            ),
            Err(IncomingPackError::Limit(_))
        ));
    }
}

#[test]
fn rejects_missing_bases_invalid_offsets_depth_and_cancelled_intake() {
    let temp = tempfile::tempdir().unwrap();
    let oid = object_id(Kind::Blob, b"abc");
    let bytes = pack(&[(
        Header::RefDelta { base_id: oid },
        vec![3, 4, 0x90, 3, 1, b'd'],
    )]);
    assert!(matches!(
        quarantine(
            Cursor::new(&bytes),
            &ScratchSpace::new(temp.path(), limits()),
            limits(),
            || false,
            no_base
        ),
        Err(IncomingPackError::MissingBase(_))
    ));
    assert!(matches!(
        quarantine(
            Cursor::new(&bytes),
            &ScratchSpace::new(temp.path(), limits()),
            ReceiveLimits {
                max_delta_depth: 0,
                ..limits()
            },
            || false,
            |_, _| Ok(Some(blob(b"abc")))
        ),
        Err(IncomingPackError::Limit("delta depth"))
    ));
    let invalid = pack(&[(
        Header::OfsDelta { base_distance: 1 },
        vec![3, 4, 0x90, 3, 1, b'd'],
    )]);
    assert!(
        quarantine(
            Cursor::new(invalid),
            &ScratchSpace::new(temp.path(), limits()),
            limits(),
            || false,
            no_base
        )
        .is_err()
    );
    assert!(matches!(
        quarantine(
            Cursor::new(bytes),
            &ScratchSpace::new(temp.path(), limits()),
            limits(),
            || true,
            no_base
        ),
        Err(IncomingPackError::Cancelled)
    ));
    assert_eq!(temp.path().read_dir().unwrap().count(), 0);
}

#[test]
fn rejects_overlong_headers_and_cancellation_after_base_lookup() {
    let temp = tempfile::tempdir().unwrap();
    let mut bytes = b"PACK\0\0\0\x02\0\0\0\x01\x60".to_vec();
    bytes.extend_from_slice(&[0x80; 40]);
    bytes.push(0);
    assert!(
        quarantine(
            Cursor::new(checksum(bytes)),
            &ScratchSpace::new(temp.path(), limits()),
            limits(),
            || false,
            no_base
        )
        .is_err()
    );
    let cancel = std::cell::Cell::new(false);
    let bytes = pack(&[(
        Header::RefDelta {
            base_id: object_id(Kind::Blob, b"abc"),
        },
        vec![3, 4, 0x90, 3, 1, b'd'],
    )]);
    let result = quarantine(
        Cursor::new(bytes),
        &ScratchSpace::new(temp.path(), limits()),
        limits(),
        || cancel.get(),
        |_, _| {
            cancel.set(true);
            Ok(Some(blob(b"abc")))
        },
    );
    assert!(matches!(result, Err(IncomingPackError::Cancelled)));
    assert_eq!(temp.path().read_dir().unwrap().count(), 0);
}

#[test]
fn preserves_base_lookup_source_errors() {
    let temp = tempfile::tempdir().unwrap();
    let bytes = pack(&[(
        Header::RefDelta {
            base_id: object_id(Kind::Blob, b"abc"),
        },
        vec![3, 4, 0x90, 3, 1, b'd'],
    )]);
    let result = quarantine(
        Cursor::new(bytes),
        &ScratchSpace::new(temp.path(), limits()),
        limits(),
        || false,
        |_, _| {
            Err(Box::new(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "lookup denied",
            )))
        },
    );
    let Err(IncomingPackError::BaseLookup { source, .. }) = result else {
        panic!("expected source error")
    };
    assert_eq!(
        source.downcast_ref::<io::Error>().unwrap().kind(),
        io::ErrorKind::PermissionDenied
    );
}

fn git(dir: &Path, args: &[&str], input: &[u8]) -> Vec<u8> {
    let mut child = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
        .env("GIT_AUTHOR_NAME", "Crab")
        .env("GIT_AUTHOR_EMAIL", "crab@example.invalid")
        .env("GIT_COMMITTER_NAME", "Crab")
        .env("GIT_COMMITTER_EMAIL", "crab@example.invalid")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{:?}: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

#[test]
fn native_git_full_and_thin_packs_reconstruct_byte_identical_objects() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source");
    std::fs::create_dir(&source).unwrap();
    git(&source, &["init", "-q"], b"");
    let mut contents = (0..3000)
        .map(|n| format!("Line {n}: deterministic content for delta compression\n"))
        .collect::<String>();
    std::fs::write(source.join("file"), &contents).unwrap();
    git(&source, &["add", "file"], b"");
    git(&source, &["commit", "-qm", "base"], b"");
    contents.push_str("A small incremental edit\n");
    std::fs::write(source.join("file"), &contents).unwrap();
    git(&source, &["add", "file"], b"");
    git(&source, &["commit", "-qm", "update"], b"");
    let space = ScratchSpace::new(temp.path(), limits());
    for (thin, revisions, space) in [
        (false, "HEAD\n", space.clone()),
        (false, "HEAD\n", space.clone().on_disk()),
        (true, "HEAD\n^HEAD^\n", space.clone()),
        (true, "HEAD\n^HEAD^\n", space.on_disk()),
    ] {
        let mut args = vec!["pack-objects", "--stdout", "--revs", "--delta-base-offset"];
        if thin {
            args.push("--thin");
        }
        let bytes = git(&source, &args, revisions.as_bytes());
        let mut lookups = 0;
        let accepted = quarantine(
            Cursor::new(bytes),
            &space,
            limits(),
            || false,
            |oid, _| {
                lookups += 1;
                let kind = git(&source, &["cat-file", "-t", &oid.to_string()], b"");
                let kind = Kind::from_bytes(kind.strip_suffix(b"\n").unwrap()).unwrap();
                let data = git(
                    &source,
                    &["cat-file", &kind.to_string(), &oid.to_string()],
                    b"",
                );
                Ok(Some(BaseObject { kind, data }.into()))
            },
        )
        .unwrap();
        if thin {
            assert!(lookups > 0, "fixture must actually use a thin base");
        } else {
            assert_eq!(lookups, 0);
        }
        let bases = accepted.objects().filter(|object| object.base).count();
        assert_eq!(bases, lookups);
        let listed = git(&source, &["rev-list", "--objects", "HEAD"], b"");
        for line in String::from_utf8(listed).unwrap().lines() {
            let oid = ObjectId::from_hex(line.split(' ').next().unwrap().as_bytes()).unwrap();
            if let Some(actual) = accepted.read_object(&oid).unwrap() {
                assert_eq!(
                    actual.data,
                    git(
                        &source,
                        &["cat-file", &actual.kind.to_string(), &oid.to_string()],
                        b""
                    )
                );
            } else {
                assert!(thin, "full pack omitted {oid}");
            }
        }
        verify_prepared_with_native_git(&accepted, temp.path());
        let expected = object_id(Kind::Blob, contents.as_bytes());
        assert_eq!(
            accepted.read_object(&expected).unwrap().unwrap().data,
            contents.as_bytes()
        );
    }
}

fn verify_prepared_with_native_git(accepted: &IncomingPack, temp: &Path) {
    use std::sync::atomic::AtomicBool;
    let prepared = accepted
        .prepare(temp, 16 * 1024 * 1024, &AtomicBool::new(false))
        .unwrap()
        .unwrap();
    verify_prepared_artifacts_with_native_git(accepted, &prepared, temp);
}

fn verify_prepared_artifacts_with_native_git(
    accepted: &IncomingPack,
    prepared: &PreparedPack,
    temp: &Path,
) -> Vec<u8> {
    // Only the deltas of a kept pack need the bases that the repository supplied.
    let is_kept = matches!(accepted.decoded, Decoded::Kept(_));
    let stored = accepted.objects().filter(|object| is_kept || !object.base);
    let stored = stored.collect::<Vec<_>>();
    let bytes = prepared.body().read().unwrap();
    assert_eq!(prepared.content_hash(), blake3::hash(&bytes));
    assert_eq!(prepared.size(), bytes.len() as u64);
    assert_eq!(prepared.object_count() as usize, stored.len());
    assert_eq!(prepared.git_sha1().as_bytes(), &bytes[bytes.len() - 20..]);

    // Native Git sees only the new self-contained pack, with no alternates or
    // source repository. It independently reconstructs every quarantined object.
    let client = tempfile::tempdir_in(temp).unwrap();
    git(client.path(), &["init", "--bare", "-q"], b"");
    let base = prepared.write_files(&client.path().join("objects/pack"));
    let locations = crate::PackLocationIter::open(
        &base.with_extension("idx"),
        &base.with_extension("rev"),
        prepared.size(),
    )
    .unwrap();
    let mut kinds = crate::decode_pack_kind_metadata(prepared.kinds(), locations).unwrap();
    kinds.sort_unstable_by_key(|(oid, _)| *oid);
    let expected = stored.iter().map(|object| (object.oid, object.kind));
    assert_eq!(kinds, expected.collect::<Vec<_>>());
    let verification = git(
        client.path(),
        &[
            "verify-pack",
            "-v",
            base.with_extension("idx").to_str().unwrap(),
        ],
        b"",
    );
    let oracle = client.path().join("oracle.idx");
    git(
        client.path(),
        &[
            "index-pack",
            "--index-version=2",
            "-o",
            oracle.to_str().unwrap(),
            base.to_str().unwrap(),
        ],
        b"",
    );
    assert_eq!(&std::fs::read(oracle).unwrap(), prepared.index());
    for object in stored {
        let bytes = git(
            client.path(),
            &[
                "cat-file",
                &object.kind.to_string(),
                &object.oid.to_string(),
            ],
            b"",
        );
        assert_eq!(
            bytes,
            accepted.read_object(&object.oid).unwrap().unwrap().data
        );
    }
    verification
}

/// Commits versions of a file that differ in one line. Together they take more room
/// than the decoded objects of a push that stay at hand.
fn commit_versions(source: &Path, versions: usize) {
    std::fs::create_dir(source).unwrap();
    git(source, &["init", "-q"], b"");
    let mut lines = (0..3000)
        .map(|n| format!("Line {n}: deterministic content for delta compression\n"))
        .collect::<Vec<_>>();
    for version in 0..versions {
        lines[version * 100] = format!("Edit {version}\n");
        std::fs::write(source.join("file"), lines.concat()).unwrap();
        git(source, &["add", "file"], b"");
        git(source, &["commit", "-qm", &version.to_string()], b"");
    }
}

#[test]
fn a_push_is_stored_as_the_client_packed_it() {
    use std::sync::atomic::AtomicBool;

    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source");
    commit_versions(&source, 12);
    let args = ["pack-objects", "--stdout", "--revs", "--delta-base-offset"];
    let [large, small] = [b"HEAD\n", b"HEAD~9\n" as &[u8]].map(|revs| git(&source, &args, revs));
    let space = ScratchSpace::new(temp.path(), limits());
    let spaces = [space.clone(), space.on_disk()];
    for (wire, space) in spaces
        .iter()
        .flat_map(|space| [(&large, space), (&small, space)])
    {
        let accepted = quarantine(Cursor::new(wire), space, limits(), || false, no_base).unwrap();
        let prepared = accepted
            .prepare(temp.path(), wire.len() as u64, &AtomicBool::new(false))
            .unwrap()
            .unwrap();
        assert!(prepared.body().read().unwrap() == *wire);
        let verified = verify_prepared_artifacts_with_native_git(&accepted, &prepared, temp.path());
        assert!(
            String::from_utf8(verified)
                .unwrap()
                .contains("chain length")
        );
        assert!(matches!(
            accepted.prepare(temp.path(), wire.len() as u64 - 1, &AtomicBool::new(false)),
            Err(PreparePackError::Limit)
        ));

        // The upload needs the pack for longer than validation needs its objects.
        drop(accepted);
        assert!(prepared.body().read().unwrap() == *wire);
        drop(prepared);
        assert_eq!(entries(temp.path()), 1);
    }
}

#[test]
fn a_thin_push_gains_only_the_objects_that_it_builds_on() {
    use std::sync::atomic::AtomicBool;

    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source");
    commit_versions(&source, 12);
    let args = [
        "pack-objects",
        "--stdout",
        "--revs",
        "--delta-base-offset",
        "--thin",
    ];
    let wire = git(&source, &args, b"HEAD\n^HEAD~9\n");
    let space = ScratchSpace::new(temp.path(), limits());
    for space in [space.clone(), space.on_disk()] {
        let mut bases = Vec::new();
        let accepted = quarantine(
            Cursor::new(&wire),
            &space,
            limits(),
            || false,
            |oid, _| {
                bases.push(*oid);
                let data = git(&source, &["cat-file", "blob", &oid.to_string()], b"");
                Ok(Some(blob(&data)))
            },
        )
        .unwrap();
        assert!(!bases.is_empty(), "the fixture must be a thin pack");
        let prepared = accepted
            .prepare(
                temp.path(),
                limits().max_pack_bytes,
                &AtomicBool::new(false),
            )
            .unwrap()
            .unwrap();
        let body = prepared.body().read().unwrap();
        let entries = 12..wire.len() - 20;
        assert!(body[entries.clone()] == wire[entries]);
        assert_eq!(
            prepared.object_count() as usize,
            accepted.received_objects() as usize + bases.len()
        );
        verify_prepared_artifacts_with_native_git(&accepted, &prepared, temp.path());
    }
}

/// Whether a pack is stored as it came. The repository has `known` already.
fn is_kept(wire: &[u8], known: &[&[u8]]) -> bool {
    use std::sync::atomic::AtomicBool;

    let limits = ReceiveLimits {
        max_delta_depth: 128,
        ..limits()
    };
    let temp = tempfile::tempdir().unwrap();
    let accepted = quarantine(
        Cursor::new(wire),
        &ScratchSpace::new(temp.path(), limits),
        limits,
        || false,
        |oid, _| {
            let data = known
                .iter()
                .find(|data| object_id(Kind::Blob, data) == *oid);
            Ok(data.map(|data| blob(data)))
        },
    )
    .unwrap();
    let prepared = accepted
        .prepare(temp.path(), limits.max_pack_bytes, &AtomicBool::new(false))
        .unwrap()
        .unwrap();
    verify_prepared_artifacts_with_native_git(&accepted, &prepared, temp.path());
    // Missing bases follow the entries of a thin pack.
    prepared.body().read().unwrap()[12..].starts_with(&wire[12..wire.len() - 20])
}

/// Two objects that take more room than those of a push that stay at hand.
pub(super) fn large() -> Vec<(Header, Vec<u8>)> {
    let objects = [vec![b'x'; 600 * 1024], vec![b'y'; 600 * 1024]];
    objects.map(|data| (Header::Blob, data)).to_vec()
}

/// `large` and a chain of deltas in front of its last object, `data`.
fn chain(mut data: Vec<u8>, depth: u32) -> Vec<u8> {
    let mut entries = large();
    entries.push((Header::Blob, data.clone()));
    for _ in 0..depth {
        let base_id = object_id(Kind::Blob, &data);
        entries.push((Header::RefDelta { base_id }, append(&data, b'd')));
        data.push(b'd');
    }
    pack(&entries)
}

#[test]
fn a_pack_that_repeats_objects_or_has_a_new_format_is_rewritten() {
    let mut version_3 = pack(&large());
    version_3.truncate(version_3.len() - 20);
    version_3[7] = 3;
    let repeated = [&large()[..], &large()[..1]].concat();
    assert!(is_kept(&pack(&large()), &[]));
    assert!(!is_kept(&pack(&repeated), &[]));
    assert!(!is_kept(&checksum(version_3), &[]));
}

#[test]
fn a_pack_with_long_or_large_delta_chains_is_rewritten() {
    assert!(is_kept(&chain(b"abc".to_vec(), MAX_KEPT_DEPTH), &[]));
    assert!(!is_kept(&chain(b"abc".to_vec(), MAX_KEPT_DEPTH + 1), &[]));

    // A read builds all objects of the chain to get the last one.
    let large = vec![b'z'; limits().max_object_bytes / 2];
    let objects = MAX_KEPT_CHAIN as u32 * 2;
    assert!(is_kept(&chain(large.clone(), objects - 2), &[]));
    assert!(!is_kept(&chain(large, objects), &[]));
}

#[test]
fn a_pack_that_needs_an_object_of_its_own_from_the_repository_is_rewritten() {
    let delta = |base: &[u8], program: Vec<u8>| {
        let base_id = object_id(Kind::Blob, base);
        (Header::RefDelta { base_id }, program)
    };
    let with_large = |entries: &[(Header, Vec<u8>)]| pack(&[&large()[..], entries].concat());
    let known: [&[u8]; 2] = [b"abc", b"abcd"];

    // The usual thin pack builds on objects that it does not have itself.
    let thin = with_large(&[
        delta(b"abc", append(b"abc", b'd')),
        delta(b"abcd", append(b"abcd", b'e')),
    ]);
    assert!(is_kept(&thin, &known[..1]));
    // Two objects are deltas of each other, and one is a delta of itself.
    let shorten = vec![4, 3, 0x90, 3];
    let cycle = with_large(&[delta(b"abcd", shorten), delta(b"abc", append(b"abc", b'd'))]);
    assert!(!is_kept(&cycle, &known[..1]));
    assert!(!is_kept(&cycle, &known[1..2]));
    let itself = with_large(&[delta(b"abc", vec![3, 3, 0x90, 3])]);
    assert!(!is_kept(&itself, &known[..1]));
    // Looked up first, the object in the middle hides how long the chain is.
    assert!(object_id(Kind::Blob, b"abcd") < object_id(Kind::Blob, b"abc"));
    assert!(!is_kept(&thin, &known[..2]));
}

#[test]
fn a_pack_keeps_the_largest_object_even_if_zlib_makes_it_longer() {
    let mut data = vec![0; limits().max_object_bytes];
    blake3::Hasher::new().finalize_xof().fill(&mut data);
    let wire = pack(&[&large()[..], &[(Header::Blob, data)]].concat());
    assert!(is_kept(&wire, &[]));
}

#[test]
fn a_pack_with_a_blown_up_entry_is_rewritten() {
    // Each block of one byte is followed by an empty one.
    let data = vec![b'z'; 2000];
    let mut padded = pack(&large());
    padded.truncate(padded.len() - 20);
    padded[11] += 1;
    Header::Blob
        .write_to(data.len() as u64, &mut padded)
        .unwrap();
    let mut encoder = ZlibEncoder::new(&mut padded, Compression::default());
    for byte in data {
        encoder.write_all(&[byte]).unwrap();
        encoder.flush().unwrap();
    }
    encoder.finish().unwrap();
    assert!(!is_kept(&checksum(padded), &[]));
}

#[test]
fn generated_delta_bases_produce_bounded_native_git_tree_deltas() {
    use std::sync::atomic::AtomicBool;

    let temp = tempfile::tempdir().unwrap();
    let mut base = Vec::new();
    let mut changed_offset = 0;
    for index in 0..4_000 {
        base.extend_from_slice(format!("100644 item-{index:05}\0").as_bytes());
        if index == 2_000 {
            changed_offset = base.len();
        }
        base.extend_from_slice(&[((index % 251) + 1) as u8; 20]);
    }
    let mut target = base.clone();
    target[changed_offset] ^= 1;
    let base_oid = object_id(Kind::Tree, &base);
    let target_oid = object_id(Kind::Tree, &target);
    let accepted = IncomingPack::from_generated_objects(
        [(Kind::Tree, target), (Kind::Tree, base)],
        temp.path(),
        ReceiveLimits {
            max_pack_bytes: 16 * 1024 * 1024,
            max_objects: 10,
            max_object_bytes: 1024 * 1024,
            max_inflated_bytes: 2 * 1024 * 1024,
            max_delta_depth: 8,
        },
        || false,
    )
    .unwrap();
    let flag = AtomicBool::new(false);
    let full = accepted
        .prepare(temp.path(), 16 * 1024 * 1024, &flag)
        .unwrap()
        .unwrap();
    let delta = accepted
        .prepare_with_delta_bases(
            temp.path(),
            16 * 1024 * 1024,
            &flag,
            &BTreeMap::from([(target_oid, base_oid)]),
            1,
            1024 * 1024,
        )
        .unwrap()
        .unwrap();

    assert!(delta.size() < full.size());
    let verification = verify_prepared_artifacts_with_native_git(&accepted, &delta, temp.path());
    let target_line = String::from_utf8(verification)
        .unwrap()
        .lines()
        .find(|line| line.starts_with(&target_oid.to_string()))
        .unwrap()
        .split_whitespace()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let base_hex = base_oid.to_string();
    assert_eq!(target_line.get(5).map(String::as_str), Some("1"));
    assert_eq!(
        target_line.get(6).map(String::as_str),
        Some(base_hex.as_str())
    );
}

#[test]
fn generated_objects_are_parsed_only_when_validation_asks() {
    use crate::receive_plan::{ReceivePlanError, Received};

    let temp = tempfile::tempdir().unwrap();
    let entry = |name: &[u8]| [b"100644 ", name, b"\0", &[1; 20]].concat();
    let sorted = [entry(b"a"), entry(b"b")].concat();
    let unsorted = [entry(b"b"), entry(b"a")].concat();
    let [valid, invalid] = [&sorted, &unsorted].map(|tree| object_id(Kind::Tree, tree));
    let pack = IncomingPack::from_generated_objects(
        [(Kind::Tree, sorted), (Kind::Tree, unsorted)],
        temp.path(),
        limits(),
        || false,
    )
    .unwrap();

    let pending = |object: &IncomingObject| matches!(object.parsed, Parsed::Pending);
    assert!(pack.objects().all(pending));
    assert!(pack.load(&valid).unwrap().is_some());
    let refused = pack.load(&invalid);
    assert!(matches!(refused, Err(ReceivePlanError::Invalid { .. })));
}

#[test]
fn generated_external_tree_base_produces_bounded_cross_pack_ref_delta() {
    use std::sync::atomic::AtomicBool;

    let temp = tempfile::tempdir().unwrap();
    let mut base = Vec::new();
    let mut changed_offset = 0;
    for index in 0..4_000 {
        base.extend_from_slice(format!("100644 item-{index:05}\0").as_bytes());
        if index == 2_000 {
            changed_offset = base.len();
        }
        base.extend_from_slice(&[((index % 251) + 1) as u8; 20]);
    }
    let mut target = base.clone();
    target[changed_offset] ^= 1;
    let base_oid = object_id(Kind::Tree, &base);
    let target_oid = object_id(Kind::Tree, &target);
    let accepted = IncomingPack::from_generated_objects(
        [(Kind::Tree, target.clone())],
        temp.path(),
        ReceiveLimits {
            max_pack_bytes: 16 * 1024 * 1024,
            max_objects: 10,
            max_object_bytes: 1024 * 1024,
            max_inflated_bytes: 2 * 1024 * 1024,
            max_delta_depth: 8,
        },
        || false,
    )
    .unwrap();
    let flag = AtomicBool::new(false);
    let full = accepted
        .prepare(temp.path(), 16 * 1024 * 1024, &flag)
        .unwrap()
        .unwrap();
    let delta = accepted
        .prepare_with_external_delta_bases(
            temp.path(),
            16 * 1024 * 1024,
            &flag,
            &BTreeMap::from([(target_oid, base_oid)]),
            &BTreeMap::from([(
                target_oid,
                ExternalDeltaBase::from_generated_object(
                    GeneratedObject::new(Kind::Tree, base.clone()).unwrap(),
                    0,
                ),
            )]),
            8,
            1024 * 1024,
        )
        .unwrap()
        .unwrap();

    assert!(delta.size() < full.size());
    assert_eq!(delta.delta_depth(&target_oid), Some(1));
    assert_eq!(full.external_delta_count(), 0);
    assert_eq!(delta.external_delta_count(), 1);
    let files = delta.write_files(temp.path());
    let locations = crate::PackLocationIter::open(
        &files.with_extension("idx"),
        &files.with_extension("rev"),
        delta.size(),
    )
    .unwrap();
    let metadata =
        crate::decode_pack_kind_metadata_with_external_deltas(delta.kinds(), locations).unwrap();
    assert_eq!(metadata, vec![(target_oid, Kind::Tree, Some(base_oid))]);
    let client = tempfile::tempdir_in(temp.path()).unwrap();
    git(client.path(), &["init", "--bare", "-q"], b"");
    let written = git(
        client.path(),
        &["hash-object", "-w", "-t", "tree", "--stdin"],
        &base,
    );
    let base_hex = base_oid.to_string();
    assert_eq!(written.strip_suffix(b"\n"), Some(base_hex.as_bytes()));
    git(
        client.path(),
        &["index-pack", "--fix-thin", "--stdin"],
        &delta.body().read().unwrap(),
    );
    assert_eq!(
        git(
            client.path(),
            &["cat-file", "tree", &target_oid.to_string()],
            b""
        ),
        target
    );
}

#[test]
fn raw_external_delta_base_with_wrong_identity_falls_back_to_full_object() {
    use std::sync::atomic::AtomicBool;

    let temp = tempfile::tempdir().unwrap();
    let base = vec![b'x'; 4096];
    let mut target = base.clone();
    target[2048] = b'y';
    let base_oid = object_id(Kind::Blob, &base);
    let target_oid = object_id(Kind::Blob, &target);
    let accepted = IncomingPack::from_generated_objects(
        [(Kind::Blob, target)],
        temp.path(),
        ReceiveLimits {
            max_pack_bytes: 16 * 1024 * 1024,
            max_objects: 10,
            max_object_bytes: 1024 * 1024,
            max_inflated_bytes: 2 * 1024 * 1024,
            max_delta_depth: 8,
        },
        || false,
    )
    .unwrap();
    let flag = AtomicBool::new(false);
    let full = accepted
        .prepare(temp.path(), 16 * 1024 * 1024, &flag)
        .unwrap()
        .unwrap();
    let mismatched = accepted
        .prepare_with_external_delta_bases(
            temp.path(),
            16 * 1024 * 1024,
            &flag,
            &BTreeMap::from([(target_oid, base_oid)]),
            &BTreeMap::from([(
                target_oid,
                ExternalDeltaBase::new(base_oid, Kind::Blob, vec![b'z'; base.len()], 0),
            )]),
            8,
            1024 * 1024,
        )
        .unwrap()
        .unwrap();

    assert_eq!(mismatched.size(), full.size());
    assert_eq!(mismatched.external_delta_count(), 0);
    assert_eq!(mismatched.delta_depth(&target_oid), Some(0));
}

#[test]
fn appended_generated_object_uses_its_verified_prefix_for_external_delta() {
    use std::sync::atomic::AtomicBool;

    let temp = tempfile::tempdir().unwrap();
    let base = GeneratedObject::new(Kind::Blob, vec![b'x'; 64 * 1024]).unwrap();
    let target = GeneratedObject::append(&base, b"suffix").unwrap();
    let target_oid = target.oid();
    assert_eq!(target.data(), [base.data(), b"suffix"].concat());
    assert_eq!(target.prefix_delta_base, Some(base.oid()));

    let accepted =
        IncomingPack::from_verified_objects([target.clone()], temp.path(), limits(), || false)
            .unwrap();
    let flag = AtomicBool::new(false);
    let full = accepted
        .prepare(temp.path(), 16 * 1024 * 1024, &flag)
        .unwrap()
        .unwrap();
    let delta = accepted
        .prepare_with_external_delta_bases(
            temp.path(),
            16 * 1024 * 1024,
            &flag,
            &BTreeMap::from([(target_oid, base.oid())]),
            &BTreeMap::from([(
                target_oid,
                ExternalDeltaBase::from_generated_object(base.clone(), 0),
            )]),
            8,
            1024 * 1024,
        )
        .unwrap()
        .unwrap();

    assert!(delta.size() < full.size());
    assert_eq!(delta.delta_depth(&target_oid), Some(1));
    assert_eq!(delta.external_delta_count(), 1);
    let client = tempfile::tempdir_in(temp.path()).unwrap();
    git(client.path(), &["init", "--bare", "-q"], b"");
    git(
        client.path(),
        &["hash-object", "-w", "-t", "blob", "--stdin"],
        base.data(),
    );
    git(
        client.path(),
        &["index-pack", "--fix-thin", "--stdin"],
        &delta.body().read().unwrap(),
    );
    assert_eq!(
        git(
            client.path(),
            &["cat-file", "blob", &target_oid.to_string()],
            b""
        ),
        target.data()
    );
}

#[test]
fn prepared_artifacts_are_deterministic_and_empty_packs_need_no_artifacts() {
    use std::sync::atomic::AtomicBool;
    let temp = tempfile::tempdir().unwrap();
    let entries = [
        (Header::Blob, b"second".to_vec()),
        (Header::Blob, Vec::new()),
    ];
    // Each pack repeats an object, so its objects are written again.
    let first = quarantine(
        Cursor::new(pack(&[&entries[..], &entries[..1]].concat())),
        &ScratchSpace::new(temp.path(), limits()),
        limits(),
        || false,
        no_base,
    )
    .unwrap();
    let mut reversed = entries.to_vec();
    reversed.reverse();
    reversed.push(entries[0].clone());
    let second = quarantine(
        Cursor::new(pack(&reversed)),
        &ScratchSpace::new(temp.path(), limits()),
        limits(),
        || false,
        no_base,
    )
    .unwrap();
    let flag = AtomicBool::new(false);
    let a = first.prepare(temp.path(), 1024, &flag).unwrap().unwrap();
    let b = second.prepare(temp.path(), 1024, &flag).unwrap().unwrap();
    assert_eq!(a.content_hash(), b.content_hash());
    assert_eq!(a.index(), b.index());
    verify_prepared_with_native_git(&first, temp.path());
    let empty = quarantine(
        Cursor::new(pack(&[])),
        &ScratchSpace::new(temp.path(), limits()),
        limits(),
        || false,
        no_base,
    )
    .unwrap();
    assert!(empty.prepare(temp.path(), 0, &flag).unwrap().is_none());
}

/// Prepares a pack for a repository that stores each of `known` as a delta of the next
/// one, and the last one in full.
fn prepare_for(known: &[&[u8]], entries: &[(Header, Vec<u8>)]) -> Option<PreparedPack> {
    let oids = known.iter().map(|data| object_id(Kind::Blob, data));
    let oids = oids.collect::<Vec<_>>();
    prepare_with(entries, |oid| {
        let place = oids.iter().position(|known| known == oid)?;
        Some(StoredBase {
            chain: Some(oids[place + 1..].to_vec()),
            ..blob(known[place])
        })
    })
}

fn prepare_with(
    entries: &[(Header, Vec<u8>)],
    stored: impl Fn(&ObjectId) -> Option<StoredBase>,
) -> Option<PreparedPack> {
    use std::sync::atomic::AtomicBool;
    let temp = tempfile::tempdir().unwrap();
    let accepted = quarantine(
        Cursor::new(pack(entries)),
        &ScratchSpace::new(temp.path(), limits()),
        limits(),
        || false,
        |oid, _| Ok(stored(oid)),
    )
    .unwrap();
    accepted
        .prepare(temp.path(), 64 * 1024, &AtomicBool::new(false))
        .unwrap()
}

/// A delta that adds a byte to `base`, which can lie in another pack.
fn appended(base: &[u8], byte: u8) -> (Header, Vec<u8>) {
    let base_id = object_id(Kind::Blob, base);
    (Header::RefDelta { base_id }, append(base, byte))
}

fn is_packed(pack: &PreparedPack, data: &[u8]) -> bool {
    let index = pack.index();
    let oid = object_id(Kind::Blob, data);
    index.windows(20).any(|bytes| bytes == oid.as_bytes())
}

#[test]
fn a_thin_push_refers_to_what_the_repository_stores() {
    let entries = [appended(b"abc", b'd'), appended(b"abc", b'e')];
    let thin = prepare_for(&[b"abc"], &entries).unwrap();
    assert!(thin.body().read().unwrap() == pack(&entries));
    let base = object_id(Kind::Blob, b"abc");
    assert_eq!(thin.external_delta_bases(), [base]);
    assert_eq!((thin.object_count(), thin.external_delta_count()), (2, 2));
    assert!(!is_packed(&thin, b"abc"));

    let temp = tempfile::tempdir().unwrap();
    let files = thin.write_files(temp.path());
    let [index, reverse] = ["idx", "rev"].map(|extension| files.with_extension(extension));
    let locations = crate::PackLocationIter::open(&index, &reverse, thin.size()).unwrap();
    let kinds = crate::decode_pack_kind_metadata_with_external_deltas(thin.kinds(), locations);
    let expected = [b"abcd", b"abce"].map(|data| {
        let oid = object_id(Kind::Blob, data);
        (oid, Kind::Blob, Some(base))
    });
    assert_eq!(kinds.unwrap(), expected);

    // A delta that builds its own base adds nothing.
    let base_id = base;
    let itself = [(Header::RefDelta { base_id }, rewrite(b"abc", b"abc"))];
    assert!(prepare_for(&[b"abc"], &itself).is_none());
}

#[test]
fn a_thin_push_brings_a_base_whose_chain_would_get_too_long() {
    // The stored versions of a file, the newest one first. The oldest one is full.
    let versions = (0..=MAX_STORED_DEPTH as u8).rev();
    let versions = versions.map(|n| (0..n).map(|byte| b'a' + byte).collect::<Vec<_>>());
    let versions = versions.collect::<Vec<_>>();
    let known = versions.iter().map(Vec::as_slice).collect::<Vec<_>>();
    let depth = |pack: &PreparedPack, data: &[u8]| pack.delta_depth(&object_id(Kind::Blob, data));

    // Seven deltas make the newest one. An eighth is one too many.
    let newest = prepare_for(&known, &[appended(known[0], b'x')]).unwrap();
    let next = [known[0], b"x"].concat();
    assert!(is_packed(&newest, known[0]));
    assert_eq!(depth(&newest, known[0]), Some(0));
    assert_eq!(depth(&newest, &next), Some(1));
    assert!(newest.external_delta_bases().is_empty());

    let older = prepare_for(&known, &[appended(known[1], b'x')]).unwrap();
    let next = [known[1], b"x"].concat();
    assert!(!is_packed(&older, known[1]));
    assert_eq!(depth(&older, &next), Some(MAX_STORED_DEPTH as u32));

    // The deltas of the push itself count as well.
    let two = prepare_for(&known, &[appended(known[1], b'x'), appended(&next, b'y')]).unwrap();
    assert!(is_packed(&two, known[1]));
    // Each base has its own chain.
    let mixed = prepare_for(
        &known,
        &[appended(known[0], b'x'), appended(known[1], b'x')],
    );
    let mixed = mixed.unwrap();
    assert!(is_packed(&mixed, known[0]) && !is_packed(&mixed, known[1]));
    let outside = object_id(Kind::Blob, known[1]);
    assert_eq!(mixed.external_delta_bases(), [outside]);
}

#[test]
fn a_thin_push_brings_the_bases_that_no_footer_has_room_for() {
    let known = (0..MAX_OUTSIDE_BASES as u32 + 2).map(u32::to_be_bytes);
    let known = known.map(|data| (object_id(Kind::Blob, &data), data));
    let known = known.collect::<BTreeMap<_, _>>();
    let entries = known.values().map(|data| appended(data, b'x'));
    let entries = entries.collect::<Vec<_>>();
    let pack = prepare_with(&entries, |oid| {
        Some(StoredBase {
            chain: Some(Vec::new()),
            ..blob(known.get(oid)?)
        })
    });
    let pack = pack.unwrap();
    let outside = known.keys().copied().take(MAX_OUTSIDE_BASES);
    assert!(outside.eq(pack.external_delta_bases().iter().copied()));
    let brought = known.values().filter(|data| is_packed(&pack, *data));
    assert_eq!(brought.count(), 2);
}

#[test]
fn a_push_that_brings_an_object_back_does_not_make_it_depend_on_itself() {
    // The repository stores `abcd` as a delta of `abc`, which comes again as a delta of
    // `abcd`, as after a revert.
    let known: [&[u8]; 3] = [b"abcd", b"abc", b"ab"];
    let base_id = object_id(Kind::Blob, b"abcd");
    let revert = |to: &[u8]| (Header::RefDelta { base_id }, rewrite(b"abcd", to));
    let back = prepare_for(&known, &[revert(b"abc")]).unwrap();
    assert!(is_packed(&back, b"abcd") && back.external_delta_bases().is_empty());
    // The same goes for an object at the end of the chain.
    let further = prepare_for(&known, &[revert(b"ab")]).unwrap();
    assert!(is_packed(&further, b"abcd"));
    // Any other object can refer to it.
    let other = prepare_for(&known, &[revert(b"xyz")]).unwrap();
    assert_eq!(other.external_delta_bases(), [base_id]);
}

#[test]
fn preparation_bounds_and_corruption_fail_without_retaining_artifacts() {
    use std::sync::atomic::AtomicBool;
    let temp = tempfile::tempdir().unwrap();
    // The pack repeats its object, which is written again for that.
    let entry = (Header::Blob, b"test data".to_vec());
    let accepted = quarantine(
        Cursor::new(pack(&[entry.clone(), entry])),
        &ScratchSpace::new(temp.path(), limits()).on_disk(),
        limits(),
        || false,
        no_base,
    )
    .unwrap();
    let flag = AtomicBool::new(false);
    let prepared = accepted.prepare(temp.path(), 1024, &flag).unwrap().unwrap();
    let exact = prepared.size();
    drop(prepared);
    for limit in [0, 19, 31, exact - 1] {
        assert!(matches!(
            accepted.prepare(temp.path(), limit, &flag),
            Err(PreparePackError::Limit)
        ));
        assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 1);
    }
    assert!(
        accepted
            .prepare(temp.path(), exact, &flag)
            .unwrap()
            .is_some()
    );
    assert!(matches!(
        accepted.prepare(temp.path(), 1024, &AtomicBool::new(true)),
        Err(PreparePackError::Cancelled)
    ));
    let Decoded::Received(ScratchBody::File(spool)) = &accepted.decoded else {
        panic!("the quarantine writes files")
    };
    std::fs::write(spool, b"bad bytes").unwrap();
    assert!(matches!(
        accepted.prepare(temp.path(), 1024, &flag),
        Err(PreparePackError::Mismatch("indexed object identities"))
    ));
    assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 1);
    std::fs::write(spool, b"short").unwrap();
    assert!(matches!(
        accepted.prepare(temp.path(), 1024, &flag),
        Err(PreparePackError::Mismatch("truncated object spool"))
    ));
    assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 1);
}
