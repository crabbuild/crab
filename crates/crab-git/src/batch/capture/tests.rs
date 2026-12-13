use super::*;

pub(super) fn fixture(bytes: &[u8]) -> (tempfile::TempDir, String) {
    let root = tempfile::tempdir().unwrap();
    let oid = gix_object::compute_hash(gix_hash::Kind::Sha1, Kind::Blob, bytes)
        .unwrap()
        .to_string();
    let path = root.path().join(&oid[..2]).join(&oid[2..]);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut encoded = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    write!(encoded, "blob {}\0", bytes.len()).unwrap();
    encoded.write_all(bytes).unwrap();
    std::fs::write(path, encoded.finish().unwrap()).unwrap();
    (root, oid)
}

#[test]
fn warm_capture_authenticates_unaligned_blocks_and_empty_eof() {
    let bytes = (0..BLOCK_BYTES + 31)
        .map(|i| (i % 251) as u8)
        .collect::<Vec<_>>();
    let (root, oid) = fixture(&bytes);
    let scratch = ScratchSpace::new(root.path(), 2 * BLOCK_BYTES as u64);
    let mut blob = capture_blob(root.path(), &oid, bytes.len() as u64, &scratch, &|| false)
        .unwrap()
        .unwrap();
    let mut selected = Vec::new();
    blob.copy_range(
        (BLOCK_BYTES - 17) as u64..(BLOCK_BYTES + 20) as u64,
        &mut selected,
        &|| false,
    )
    .unwrap();
    assert_eq!(selected, bytes[BLOCK_BYTES - 17..BLOCK_BYTES + 20]);
    blob.copy_range(
        bytes.len() as u64..bytes.len() as u64,
        &mut std::io::sink(),
        &|| false,
    )
    .unwrap();
}

#[test]
fn corrupt_owned_capture_never_uses_unchanged_origin_metadata_as_proof() {
    let (root, oid) = fixture(b"original captured body");
    let scratch = ScratchSpace::new(root.path(), 1024_u64);
    let mut blob = capture_blob(root.path(), &oid, 22, &scratch, &|| false)
        .unwrap()
        .unwrap();
    blob.file.seek(SeekFrom::Start(21)).unwrap();
    blob.file.write_all(b"!").unwrap();
    assert!(blob.source_unchanged().unwrap());
    let error = blob
        .copy_range(0..4, &mut std::io::sink(), &|| false)
        .unwrap_err();
    assert!(error.to_string().contains("block checksum differs"));
}

#[test]
fn observed_source_replacement_invalidates_a_healthy_capture() {
    let (root, oid) = fixture(b"original captured body");
    let scratch = ScratchSpace::new(root.path(), 1024_u64);
    let blob = capture_blob(root.path(), &oid, 22, &scratch, &|| false)
        .unwrap()
        .unwrap();
    let original = root.path().join(&oid[..2]).join(&oid[2..]);
    std::fs::rename(&original, root.path().join("old-object")).unwrap();
    std::fs::write(original, b"corrupt replacement").unwrap();
    assert!(!blob.source_unchanged().unwrap());
}

#[test]
fn captured_bytes_share_admission_until_the_file_closes() {
    let (root, oid) = fixture(b"12345678");
    let scratch = ScratchSpace::new(root.path(), 8_u64);
    let blob = capture_blob(root.path(), &oid, 8, &scratch, &|| false)
        .unwrap()
        .unwrap();
    assert!(capture_blob(root.path(), &oid, 8, &scratch, &|| false).is_err());
    drop(blob);
    assert!(
        capture_blob(root.path(), &oid, 8, &scratch, &|| false)
            .unwrap()
            .is_some()
    );
}

#[test]
fn cancelled_capture_releases_admission_for_a_fresh_read() {
    let (root, oid) = fixture(b"12345678");
    let scratch = ScratchSpace::new(root.path(), 8_u64);
    let error = capture_blob(root.path(), &oid, 8, &scratch, &|| true)
        .err()
        .unwrap();
    assert_eq!(error.kind(), io::ErrorKind::Interrupted);
    assert!(
        capture_blob(root.path(), &oid, 8, &scratch, &|| false)
            .unwrap()
            .is_some()
    );
}
