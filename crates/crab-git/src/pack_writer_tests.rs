use super::*;

#[test]
fn streamed_pack_round_trips_through_native_git() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("generated.pack");
    let data = vec![b'x'; 192 * 1024];
    let objects = [
        (Kind::Blob, data.as_slice()),
        (Kind::Blob, b"second".as_slice()),
    ];
    let output = io::BufWriter::new(std::fs::File::create(&path).unwrap());
    write_pack(
        output,
        objects
            .iter()
            .map(|(kind, bytes)| Ok((*kind, bytes.len() as u64, *bytes))),
        1024 * 1024,
        || false,
    )
    .unwrap();
    let pack = std::fs::read(&path).unwrap();
    crate::pack::verify_pack_sha1(&pack).unwrap();
    let index = std::process::Command::new("git")
        .arg("index-pack")
        .arg("--strict")
        .arg(&path)
        .output()
        .unwrap();
    assert!(
        index.status.success(),
        "{}",
        String::from_utf8_lossy(&index.stderr)
    );
    let verify = std::process::Command::new("git")
        .args(["verify-pack", "-v"])
        .arg(path.with_extension("idx"))
        .output()
        .unwrap();
    assert!(
        verify.status.success(),
        "{}",
        String::from_utf8_lossy(&verify.stderr)
    );
    let rows = String::from_utf8(verify.stdout).unwrap();
    for (kind, bytes) in objects {
        let oid = crate::incoming_pack::object_id(kind, bytes);
        let expected = [oid.to_string(), "blob".to_owned(), bytes.len().to_string()];
        assert!(
            rows.lines().any(|line| line
                .split_whitespace()
                .take(3)
                .eq(expected.iter().map(String::as_str))),
            "{rows}"
        );
    }
}

#[test]
fn appending_authenticates_the_base_and_preserves_pack_entries() {
    let original = (Kind::Blob, 4, b"base".as_slice());
    let extra = (Kind::Blob, 3, b"new".as_slice());
    let mut base = Vec::new();
    write_pack(&mut base, [Ok(original)].into_iter(), 1024, || false).unwrap();
    let mut expected = Vec::new();
    write_pack(
        &mut expected,
        [Ok(original), Ok(extra)].into_iter(),
        1024,
        || false,
    )
    .unwrap();
    let mut extended = Vec::new();
    append_objects(
        &mut extended,
        &mut base.as_slice(),
        base.len() as u64,
        [Ok(extra)].into_iter(),
        1024,
        || false,
    )
    .unwrap();
    assert_eq!(extended, expected);
    let last = base.len() - 1;
    base[last] ^= 1;
    assert!(matches!(
        append_objects(
            Vec::new(),
            &mut base.as_slice(),
            base.len() as u64,
            [Ok(extra)].into_iter(),
            1024,
            || false
        ),
        Err(Error::BasePack)
    ));
}

#[test]
fn output_limit_includes_trailer_without_writing_past_limit() {
    let mut complete = Vec::new();
    write_pack(
        &mut complete,
        std::iter::once(Ok((Kind::Blob, 3, b"abc".as_slice()))),
        1024,
        || false,
    )
    .unwrap();
    for maximum in [0, 11, complete.len() as u64 - 1, complete.len() as u64] {
        let mut output = Vec::new();
        let result = write_pack(
            &mut output,
            std::iter::once(Ok((Kind::Blob, 3, b"abc".as_slice()))),
            maximum,
            || false,
        );
        if maximum == complete.len() as u64 {
            assert_eq!(output, complete);
            result.unwrap();
        } else {
            assert!(matches!(result, Err(Error::Limit)));
            assert!(output.len() as u64 <= maximum);
        }
    }
}

#[test]
fn object_length_mismatch_never_produces_a_successful_pack() {
    for size in [2, 4] {
        let result = write_pack(
            Vec::new(),
            std::iter::once(Ok((Kind::Blob, size, b"abc".as_slice()))),
            1024,
            || false,
        );
        assert!(matches!(result, Err(Error::ObjectSize) | Err(Error::Io(_))));
    }
}

#[test]
fn cancellation_stops_reading_between_bounded_chunks() {
    use std::cell::Cell;
    struct Reader<'a>(&'a Cell<usize>);
    impl Read for Reader<'_> {
        fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
            assert!(bytes.len() <= 64 * 1024);
            bytes.fill(b'x');
            self.0.set(self.0.get() + bytes.len());
            Ok(bytes.len())
        }
    }
    let read = Cell::new(0);
    let result = write_pack(
        Vec::new(),
        std::iter::once(Ok((Kind::Blob, 1024 * 1024, Reader(&read)))),
        1024 * 1024,
        || read.get() != 0,
    );
    assert!(matches!(result, Err(Error::Cancelled)));
    assert_eq!(read.get(), 64 * 1024);
}

#[test]
fn short_output_writes_preserve_the_pack_checksum() {
    struct Short(Vec<u8>);
    impl Write for Short {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let count = bytes.len().min(3);
            self.0.extend_from_slice(&bytes[..count]);
            Ok(count)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut output = Short(Vec::new());
    write_pack(
        &mut output,
        std::iter::once(Ok((Kind::Blob, 3, b"abc".as_slice()))),
        1024,
        || false,
    )
    .unwrap();
    crate::pack::verify_pack_sha1(&output.0).unwrap();
}

#[test]
fn backend_errors_retain_the_original_io_source() {
    struct Denied;
    impl Write for Denied {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::from(io::ErrorKind::PermissionDenied))
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let result = write_pack(
        Denied,
        std::iter::once(Ok((Kind::Blob, 3, b"abc".as_slice()))),
        1024,
        || false,
    );
    assert!(
        matches!(result, Err(Error::Io(source)) if source.kind() == io::ErrorKind::PermissionDenied)
    );
}

#[test]
fn parallel_entries_preserve_stream_bytes_and_total_limit() {
    let body = (0..(2 << 20)).map(|i| (i % 251) as u8).collect::<Vec<_>>();
    let objects = [
        (Kind::Blob, &body[..1_000_000]),
        (Kind::Tree, &[][..]),
        (Kind::Blob, &body[3..]),
        (Kind::Blob, &body[..1_100_000]),
        (Kind::Blob, &body[1..]),
    ];
    let mut serial = Vec::new();
    write_pack(
        &mut serial,
        objects
            .iter()
            .map(|&(kind, data)| Ok((kind, data.len() as u64, data))),
        u64::MAX,
        || false,
    )
    .unwrap();
    let limit = serial.len() as u64;
    assert_eq!(pack_slices(&objects, limit, || false).unwrap(), serial);
    for maximum in [0, 32, limit - 1] {
        assert!(matches!(
            pack_slices(&objects, maximum, || false),
            Err(Error::Limit)
        ));
    }
    assert!(matches!(
        pack_slices(&objects, limit, || true),
        Err(Error::Cancelled)
    ));
}
