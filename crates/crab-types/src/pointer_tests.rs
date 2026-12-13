use super::*;
use std::error::Error;

fn sample_hash() -> [u8; 32] {
    let mut h = [0u8; 32];
    for (i, byte) in h.iter_mut().enumerate() {
        *byte = i as u8;
    }
    h
}

fn sample_shard_hint() -> [u8; 32] {
    let mut h = [0u8; 32];
    for (i, byte) in h.iter_mut().enumerate() {
        *byte = 0xff - i as u8;
    }
    h
}

fn sample_pointer() -> Pointer {
    Pointer {
        file_hash: sample_hash(),
        size: 1_048_576,
        shard_hint: None,
    }
}

#[test]
fn invalid_utf8_retains_failure_position() {
    let mut bytes = sample_pointer().serialize();
    bytes[10] = 0xff;
    let error = Pointer::parse(&bytes).unwrap_err();
    let source = error
        .source()
        .and_then(|source| source.downcast_ref::<std::str::Utf8Error>())
        .unwrap();

    assert_eq!(source.valid_up_to(), 10);
}

#[test]
fn invalid_sizes_retain_integer_error_kind() {
    use std::num::IntErrorKind;

    for (size, expected) in [
        ("", IntErrorKind::Empty),
        ("no", IntErrorKind::InvalidDigit),
        ("-42", IntErrorKind::InvalidDigit),
        ("18446744073709551616", IntErrorKind::PosOverflow),
    ] {
        let raw = format!(
            "{VERSION_LINE}\nfile-hash {}\nsize {size}\n",
            "0".repeat(64)
        );
        let error = Pointer::parse(raw.as_bytes()).unwrap_err();
        let source = error
            .source()
            .and_then(|source| source.downcast_ref::<std::num::ParseIntError>())
            .unwrap();

        assert_eq!(source.kind(), &expected, "size {size:?}");
    }
}

#[test]
fn wire_format_failure_has_no_synthetic_source() {
    let error = Pointer::parse(b"wrong version\n").unwrap_err();

    assert!(error.source().is_none());
}

#[test]
fn pointer_round_trips() {
    let pointer = sample_pointer();

    let bytes = pointer.serialize();
    assert_eq!(Pointer::parse(&bytes), Ok(pointer));
}

#[test]
fn pointer_round_trips_with_shard_hint() {
    let pointer = sample_pointer().with_shard_hint(sample_shard_hint());

    let bytes = pointer.serialize();
    assert_eq!(Pointer::parse(&bytes), Ok(pointer));
}

#[test]
fn parses_valid_pointer() {
    let raw = b"version https://crab.dev/spec/v1\n\
file-hash 000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f\n\
size 1048576\n";

    let pointer = Pointer::parse(raw).unwrap();

    assert_eq!(pointer.file_hash, sample_hash());
    assert_eq!(pointer.size, 1_048_576);
    assert_eq!(pointer.shard_hint, None);
}

#[test]
fn parses_pointer_with_shard_hint() {
    let raw = b"version https://crab.dev/spec/v1\n\
file-hash 000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f\n\
size 1048576\n\
shard-hint fffefdfcfbfaf9f8f7f6f5f4f3f2f1f0efeeedecebeae9e8e7e6e5e4e3e2e1e0\n";

    let pointer = Pointer::parse(raw).unwrap();

    assert_eq!(pointer.file_hash, sample_hash());
    assert_eq!(pointer.size, 1_048_576);
    assert_eq!(pointer.shard_hint, Some(sample_shard_hint()));
}

#[test]
fn parses_unknown_trailing_line_without_shard_hint() {
    let raw = b"version https://crab.dev/spec/v1\n\
file-hash 000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f\n\
size 1048576\n\
future-ext some-value\n";

    let pointer = Pointer::parse(raw).unwrap();

    assert_eq!(pointer.shard_hint, None);
}

#[test]
fn rejects_wrong_version() {
    let raw = b"version https://crab.dev/spec/v2\n\
file-hash 000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f\n\
size 1048576\n";

    let err = Pointer::parse(raw).unwrap_err();

    assert!(err.to_string().contains("unexpected version line"));
}

#[test]
fn rejects_invalid_hex() {
    let raw = b"version https://crab.dev/spec/v1\n\
file-hash zz0102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f\n\
size 1048576\n";

    let err = Pointer::parse(raw).unwrap_err();
    assert!(err.to_string().contains("invalid hex character"));
}

#[test]
fn rejects_short_hex() {
    let raw = b"version https://crab.dev/spec/v1\n\
file-hash abcd\n\
size 1048576\n";

    let err = Pointer::parse(raw).unwrap_err();

    assert!(err.to_string().contains("64 hex chars"));
}

#[test]
fn rejects_invalid_size() {
    let raw = b"version https://crab.dev/spec/v1\n\
file-hash 000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f\n\
size notanumber\n";

    let err = Pointer::parse(raw).unwrap_err();

    assert!(err.to_string().contains("invalid size"));
}

#[test]
fn rejects_negative_size() {
    let raw = b"version https://crab.dev/spec/v1\n\
file-hash 000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f\n\
size -42\n";

    let err = Pointer::parse(raw).unwrap_err();

    assert!(err.to_string().contains("invalid size"));
}

#[test]
fn serializes_three_line_format() {
    let bytes = sample_pointer().serialize();
    let text = std::str::from_utf8(&bytes).unwrap();

    assert_eq!(
        text,
        "version https://crab.build/spec/v1\n\
file-hash 000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f\n\
size 1048576\n"
    );
}

#[test]
fn serializes_four_line_format_with_shard_hint() {
    let bytes = sample_pointer()
        .with_shard_hint(sample_shard_hint())
        .serialize();
    let text = std::str::from_utf8(&bytes).unwrap();

    assert_eq!(
        text,
        "version https://crab.build/spec/v1\n\
file-hash 000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f\n\
size 1048576\n\
shard-hint fffefdfcfbfaf9f8f7f6f5f4f3f2f1f0efeeedecebeae9e8e7e6e5e4e3e2e1e0\n"
    );
}

#[test]
fn serialized_pointer_stays_within_size_budget() {
    let pointer = Pointer {
        file_hash: [0xff; 32],
        size: u64::MAX,
        shard_hint: Some([0xaa; 32]),
    };

    assert!(pointer.serialize().len() <= MAX_POINTER_SIZE);
}

#[test]
fn with_shard_hint_attaches_hint_without_changing_identity() {
    let pointer = sample_pointer();

    let hinted = pointer.with_shard_hint(sample_shard_hint());

    assert_eq!(hinted.file_hash, sample_hash());
    assert_eq!(hinted.size, 1_048_576);
    assert_eq!(hinted.shard_hint, Some(sample_shard_hint()));
}

#[test]
fn detects_valid_pointer() {
    let pointer = sample_pointer();

    assert!(is_pointer(&pointer.serialize()));
}

#[test]
fn detects_valid_pointer_with_shard_hint() {
    let pointer = sample_pointer().with_shard_hint(sample_shard_hint());

    assert!(is_pointer(&pointer.serialize()));
}

#[test]
fn rejects_non_pointer_blobs() {
    assert!(!is_pointer(b""));
    assert!(!is_pointer(&(0..128).collect::<Vec<u8>>()));
    assert!(!is_pointer(b"hello world\n"));
}

#[test]
fn rejects_pointer_without_trailing_lf() {
    let raw = b"version https://crab.dev/spec/v1\n\
file-hash 000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f\n\
size 1048576";

    assert!(!is_pointer(raw));
}

#[test]
fn rejects_pointer_over_size_budget() {
    let mut large = sample_pointer().serialize();
    large.resize(MAX_POINTER_SIZE + 1, b' ');

    assert!(!is_pointer(&large));
}

#[test]
fn rejects_pointer_with_wrong_line_count() {
    let two_lines = b"version https://crab.dev/spec/v1\n\
file-hash 000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f\n";
    let five_lines = b"version https://crab.dev/spec/v1\n\
file-hash 000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f\n\
size 1048576\n\
extra1 foo\n\
extra2 bar\n";

    assert!(!is_pointer(two_lines));
    assert!(!is_pointer(five_lines));
}

#[test]
fn rejects_pointer_with_bad_hash_or_size_grammar() {
    let bad_hash = b"version https://crab.dev/spec/v1\n\
file-hash zz0102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f\n\
size 1048576\n";
    let bad_size = b"version https://crab.dev/spec/v1\n\
file-hash 000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f\n\
size abc\n";

    assert!(!is_pointer(bad_hash));
    assert!(!is_pointer(bad_size));
}

#[test]
fn rejects_pointer_with_bad_shard_hint_grammar() {
    let bad_hex = b"version https://crab.dev/spec/v1\n\
file-hash 000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f\n\
size 1048576\n\
shard-hint zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz\n";
    let short_hex = b"version https://crab.dev/spec/v1\n\
file-hash 000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f\n\
size 1048576\n\
shard-hint abcd\n";

    assert!(!is_pointer(bad_hex));
    assert!(!is_pointer(short_hex));
}
