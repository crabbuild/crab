use proptest::prelude::*;

use super::*;

/// Applies what [`encode`] wrote. Returns the size of the delta too.
fn encoded(base: &[u8], target: &[u8]) -> Option<(usize, Vec<u8>)> {
    let bytes = encode(base, target)?;
    let delta = parse(&bytes, target.len()).expect("parse an encoded delta");
    let result = apply(base, delta, || false).expect("apply an encoded delta");
    Some((bytes.len(), result))
}

#[test]
fn common_edges_around_a_change_become_copies() {
    for prefix in [0, 1, 63, 64, 65, 127, 128, 129, 256] {
        for suffix in [0, 1, 63, 64, 65, 127, 128, 129, 256] {
            let mut base = vec![1; prefix];
            base.extend_from_slice(&[2; 7]);
            base.extend(vec![4; suffix]);
            let mut target = vec![1; prefix];
            target.extend_from_slice(&[3; 11]);
            target.extend(vec![4; suffix]);
            match encoded(&base, &target) {
                Some((_, result)) => assert_eq!(result, target),
                None => assert!(prefix + suffix < 128),
            }
        }
    }
}

#[test]
fn an_object_without_common_blocks_has_no_delta() {
    let base = noise(1, 10_000);

    assert!(encode(&base, &noise(2, 10_000)).is_none());
    assert!(encode(&base, b"").is_none());
    assert!(encode(b"", &base).is_none());
}

#[test]
fn a_directory_with_many_changed_ids_shares_the_rest() {
    let base = noise(3, 40 * 1_000);
    let mut target = base.clone();
    // Each entry holds 20 bytes for its name and mode, and then the ID.
    for entry in (0..1_000).step_by(100) {
        target[40 * entry + 20..][..20].copy_from_slice(&noise(entry as u64 + 10, 20));
    }

    let (size, result) = encoded(&base, &target).expect("a delta");

    assert_eq!(result, target);
    // Ten inserts of 21 bytes, eleven copies of at most 7, and two sizes of 3.
    assert!(size <= 10 * 21 + 11 * 7 + 6, "{size}");
}

#[test]
fn a_moved_part_is_copied_from_its_old_place() {
    let base = noise(4, 30_000);
    let target = [&base[20_001..], b"between", &base[..20_001]].concat();

    let (size, result) = encoded(&base, &target).expect("a delta");

    assert_eq!(result, target);
    assert!(size < 100, "{size}");
}

/// Bytes that hold no block twice.
fn noise(seed: u64, bytes: usize) -> Vec<u8> {
    let blocks = (0_u64..).map(|block| blake3::hash(&[seed, block].map(u64::to_be_bytes).concat()));
    blocks
        .flat_map(|block| *block.as_bytes())
        .take(bytes)
        .collect()
}

proptest! {
    #[test]
    fn encoded_deltas_give_their_target(
        base in proptest::collection::vec(0_u8..4, 0..600),
        edits in proptest::collection::vec((any::<prop::sample::Index>(), 0..80_usize, proptest::collection::vec(0_u8..4, 0..80)), 0..6),
        // Copies can come from anywhere, so repeat a part of the base too.
        repeated in any::<(prop::sample::Index, prop::sample::Index)>(),
    ) {
        let mut target = base.clone();
        for (at, removed, inserted) in edits {
            let start = at.index(target.len() + 1);
            let end = target.len().min(start + removed);
            target.splice(start..end, inserted);
        }
        let (one, other) = (repeated.0.index(base.len() + 1), repeated.1.index(base.len() + 1));
        target.extend_from_slice(&base[one.min(other)..one.max(other)]);

        if let Some((size, result)) = encoded(&base, &target) {
            prop_assert!(size < target.len());
            prop_assert_eq!(result, target);
        }
    }

    #[test]
    fn a_change_between_long_common_edges_always_has_a_delta(
        prefix in proptest::collection::vec(any::<u8>(), 128..1024),
        old in proptest::collection::vec(any::<u8>(), 0..128),
        new in proptest::collection::vec(any::<u8>(), 0..128),
        suffix in proptest::collection::vec(any::<u8>(), 0..1024),
    ) {
        let base = [prefix.as_slice(), &old, &suffix].concat();
        let target = [prefix.as_slice(), &new, &suffix].concat();
        let (_, result) = encoded(&base, &target).expect("a delta");
        prop_assert_eq!(result, target);
    }
}

#[test]
fn validation_and_reconstruction_reject_the_same_malformed_instructions() {
    for (instructions, result_size, reason) in [
        (&[0][..], 0, DeltaCorruption::ReservedCommand),
        (&[0x91][..], 1, DeltaCorruption::InstructionTruncated),
        (&[0x91, 0][..], 1, DeltaCorruption::InstructionTruncated),
        (&[2, b'a'][..], 2, DeltaCorruption::InstructionTruncated),
        (&[0x91, 2, 2][..], 2, DeltaCorruption::CopyOutOfBounds),
        (&[0x90, 3][..], 2, DeltaCorruption::ResultSizeMismatch),
        (&[1, b'a'][..], 2, DeltaCorruption::ResultSizeMismatch),
        (&[2, b'a', b'b'][..], 1, DeltaCorruption::ResultSizeMismatch),
    ] {
        let delta = Delta {
            base_size: 3,
            result_size,
            instructions,
        };
        let validation = validate(&delta, || false);
        let reconstruction = apply(b"abc", delta, || false);
        for result in [validation, reconstruction.map(|_| ())] {
            assert!(matches!(result, Err(DeltaError::Invalid(actual)) if actual == reason));
        }
    }
}

#[test]
fn omitted_copy_size_means_64_kib_in_both_paths() {
    let base = vec![b'x'; 65_536];
    let delta = Delta {
        base_size: base.len(),
        result_size: base.len(),
        instructions: &[0x80],
    };
    validate(&delta, || false).expect("valid implicit copy size");

    assert_eq!(apply(&base, delta, || false).expect("copy base"), base);
}

#[test]
fn rejects_overflowing_size_headers_before_allocation() {
    let mut bytes = vec![0xff; 9];
    bytes.extend_from_slice(&[0x02, 0]);
    assert!(matches!(
        parse(&bytes, usize::MAX),
        Err(DeltaError::Invalid(DeltaCorruption::SizeHeader))
    ));
}

#[test]
fn applies_copy_and_insert_instructions() {
    let bytes = [5, 8, 0x90, 3, 3, b'X', b'Y', b'Z', 0x91, 3, 2];
    let delta = parse(&bytes, 8).expect("parse delta");
    let result = apply(b"abcde", delta, || false).expect("apply delta");
    assert_eq!(result, b"abcXYZde");
}

#[test]
fn rejects_copy_beyond_base() {
    let bytes = [3, 4, 0x91, 2, 4];
    let delta = parse(&bytes, 4).expect("parse delta");
    assert!(apply(b"abc", delta, || false).is_err());
}

#[test]
fn metadata_validation_rejects_copy_beyond_base_without_allocating_output() {
    let bytes = [3, 4, 0x91, 2, 4];
    let delta = parse(&bytes, 4).expect("parse delta");
    assert!(matches!(
        validate(&delta, || false),
        Err(DeltaError::Invalid(DeltaCorruption::CopyOutOfBounds))
    ));
}

#[test]
fn metadata_validation_honors_cancellation() {
    let bytes = [3, 3, 0x90, 3];
    let delta = parse(&bytes, 3).expect("parse delta");

    assert!(matches!(
        validate(&delta, || true),
        Err(DeltaError::Cancelled)
    ));
}

#[test]
fn seekable_delta_copy_uses_the_same_instruction_validation() {
    for encoded in [
        &[5, 8, 0x90, 3, 3, b'X', b'Y', b'Z', 0x91, 3, 2][..],
        &[5, 4, 0x91, 4, 2][..],
        &[5, 0, 0][..],
        &[5, 1, 2, b'x'][..],
        &[5, 3, 1, b'x'][..],
    ] {
        let parsed = parse(encoded, 16).unwrap();
        let buffered = apply(b"abcde", parsed, || false);
        let mut streamed = Vec::new();
        let result = copy(
            encoded,
            &mut io::Cursor::new(b"abcde"),
            5,
            &mut streamed,
            16,
            &|| false,
        );
        match (buffered, result) {
            (Ok(expected), Ok(_)) => assert_eq!(streamed, expected),
            (Err(DeltaError::Invalid(expected)), Err(DeltaError::Invalid(actual))) => {
                assert_eq!(actual, expected)
            }
            result => panic!("buffered and streamed behavior differs: {result:?}"),
        }
    }
}

#[test]
fn seekable_delta_copy_preserves_source_interruption() {
    struct Interrupted;
    impl Read for Interrupted {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "read interrupted",
            ))
        }
    }
    let error = copy(
        Interrupted,
        &mut io::Cursor::new(b"abc"),
        3,
        &mut Vec::new(),
        16,
        &|| false,
    )
    .unwrap_err();
    assert!(matches!(error, DeltaError::Io(source) if source.kind() == io::ErrorKind::Interrupted));
}
