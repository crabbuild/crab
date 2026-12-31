use super::*;
use crate::core::error::CrabError;

#[test]
fn operands_preserve_bytes_and_accept_crlf_and_final_eof() {
    let values = read_lines(
        &b"main\r\n\n main \nHEAD~1"[..],
        256,
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(values, ["main", " main ", "HEAD~1"]);
}

#[test]
fn invalid_encoding_and_control_bytes_reject_the_entire_input() {
    for input in [b"main\n\xff\n".as_slice(), b"main\nHEAD\0\n", b"main\r"] {
        assert!(matches!(
            read_lines(input, 256, &CancellationToken::new()),
            Err(CrabError::Io(error)) if error.kind() == io::ErrorKind::InvalidData
        ));
    }
}

#[test]
fn raw_input_and_retained_inventory_have_independent_limits() {
    let cancel = CancellationToken::new();
    assert!(read_lines(&b"\n\n\n\n"[..], 4, &cancel).unwrap().is_empty());
    assert!(read_lines(&b"\n\n\n\n\n"[..], 4, &cancel).is_err());
    assert_eq!(read_lines(&b"a\nb\n"[..], 64, &cancel).unwrap(), ["a", "b"]);
    assert!(matches!(
        read_lines(&b"a\nb\nc\n"[..], 64, &cancel),
        Err(CrabError::Io(error)) if error.to_string().contains("inventory limit")
    ));
}

#[test]
fn one_oversized_line_fails_before_reading_unbounded_input() {
    let input = vec![b'a'; MAX_LINE_BYTES as usize + 1];
    assert!(matches!(
        read_lines(input.as_slice(), MAX_CAPTURE_BYTES, &CancellationToken::new()),
        Err(CrabError::Io(error)) if error.to_string().contains("line limit")
    ));
}

#[test]
fn read_errors_and_precancellation_are_preserved() {
    struct Failed;
    impl Read for Failed {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::from(io::ErrorKind::PermissionDenied))
        }
    }
    let cancel = CancellationToken::new();
    assert!(matches!(
        read_lines(io::BufReader::new(Failed), 256, &cancel),
        Err(CrabError::Io(error)) if error.kind() == io::ErrorKind::PermissionDenied
    ));
    cancel.cancel();
    assert!(matches!(
        read_lines(io::BufReader::new(Failed), 256, &cancel),
        Err(CrabError::Cancelled)
    ));
}
