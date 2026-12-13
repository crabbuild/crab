use super::*;

fn hash() -> MerkleHash {
    [1; 32].into()
}

#[test]
fn exact_output_preserves_bytes() {
    let buffer = ReconstructionBuffer::new(5).unwrap();
    let mut writer = buffer.writer();
    writer.write_all(b"ab").unwrap();
    writer.write_all(b"cde").unwrap();
    assert_eq!(buffer.finish(Ok(()), &hash()).unwrap(), b"abcde");
}

#[test]
fn overlong_output_cannot_grow_the_buffer() {
    let buffer = ReconstructionBuffer::new(3).unwrap();
    let mut writer = buffer.writer();
    let capacity = buffer.0.lock().unwrap().bytes.as_ref().unwrap().capacity();
    writer.write_all(b"ab").unwrap();
    assert!(writer.write_all(b"cd").is_err());
    assert_eq!(
        buffer.0.lock().unwrap().bytes.as_ref().unwrap().capacity(),
        capacity
    );
    assert_eq!(buffer.0.lock().unwrap().bytes.as_ref().unwrap(), b"ab");
    assert!(matches!(
        buffer.finish(Ok(()), &hash()),
        Err(ReadError::CorruptObject { .. })
    ));
}

#[test]
fn short_success_is_an_integrity_failure() {
    let buffer = ReconstructionBuffer::new(3).unwrap();
    buffer.writer().write_all(b"ab").unwrap();
    assert!(matches!(
        buffer.finish(Ok(()), &hash()),
        Err(ReadError::CorruptObject { .. })
    ));
}

#[test]
fn source_failure_is_not_replaced_by_short_output() {
    let buffer = ReconstructionBuffer::new(3).unwrap();
    let source = ReadError::Io(io::Error::from(io::ErrorKind::PermissionDenied));
    assert!(
        matches!(buffer.finish(Err(source), &hash()), Err(ReadError::Io(error)) if error.kind() == io::ErrorKind::PermissionDenied)
    );
}

#[test]
fn impossible_capacity_returns_an_error_without_panicking() {
    assert!(
        matches!(ReconstructionBuffer::new(u64::MAX), Err(ReadError::Io(error)) if error.kind() == io::ErrorKind::OutOfMemory)
    );
}

#[test]
fn dropping_owner_releases_buffer_despite_a_live_writer() {
    let buffer = ReconstructionBuffer::new(1024).unwrap();
    let state = Arc::clone(&buffer.0);
    let mut writer = buffer.writer();
    drop(buffer);
    assert!(state.lock().unwrap().bytes.is_none());
    assert_eq!(
        writer.write(b"late").unwrap_err().kind(),
        io::ErrorKind::BrokenPipe
    );
}

#[test]
fn finishing_buffer_closes_a_retained_writer() {
    let buffer = ReconstructionBuffer::new(1).unwrap();
    let mut writer = buffer.writer();
    writer.write_all(b"a").unwrap();
    assert_eq!(buffer.finish(Ok(()), &hash()).unwrap(), b"a");
    assert_eq!(
        writer.write(b"late").unwrap_err().kind(),
        io::ErrorKind::BrokenPipe
    );
}
