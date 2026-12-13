use super::*;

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
