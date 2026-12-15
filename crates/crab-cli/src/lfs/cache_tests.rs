use super::*;

#[test]
fn cache_hashing_matches_published_sha256_vectors() {
    // Fixed external digests keep the writer and verifier from agreeing
    // on the same hashing regression after a dependency/backend change.
    for (content, expected) in [
        (
            Vec::new(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        ),
        (
            b"abc".to_vec(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        ),
        (
            vec![b'a'; 1_000_000],
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut writer = ObjectWriter::new(dir.path()).unwrap();
        for chunk in content.chunks(63) {
            writer.write_all(chunk).unwrap();
        }
        let staged = writer.finish().unwrap();
        assert_eq!(hex_encode(staged.oid()), expected);
        let oid = *staged.oid();
        let path = staged.install(dir.path()).unwrap();
        let mut output = Vec::new();
        stream_verified(&path, &oid, content.len() as u64, |bytes| {
            output.extend_from_slice(bytes);
            Ok(())
        })
        .unwrap();
        assert_eq!(output, content);
    }
}

#[test]
fn streamed_bytes_remain_tentative_until_digest_verification() {
    let dir = tempfile::tempdir().unwrap();
    let content = vec![0x5a; 3 * 64 * 1024];
    let oid = Sha256::digest(&content).into();
    let path = install_bytes(dir.path(), &oid, content.len() as u64, &content).unwrap();
    let mut emitted = 0;
    let result = stream_verified(&path, &oid, content.len() as u64, |bytes| {
        emitted += bytes.len();
        if emitted == bytes.len() {
            std::fs::write(&path, vec![0; content.len()]).unwrap();
        }
        Ok(())
    });
    assert!(matches!(result, Err(CrabError::LfsObjectCorrupt { .. })));
}

#[test]
fn verified_stream_emits_exact_valid_content_in_bounded_chunks() {
    let dir = tempfile::tempdir().unwrap();
    for content in [Vec::new(), vec![0x5a; 3 * 64 * 1024 + 1]] {
        let oid = Sha256::digest(&content).into();
        let path = install_bytes(dir.path(), &oid, content.len() as u64, &content).unwrap();
        let mut actual = Vec::new();
        stream_verified(&path, &oid, content.len() as u64, |bytes| {
            assert!(bytes.len() <= 64 * 1024);
            actual.extend_from_slice(bytes);
            Ok(())
        })
        .unwrap();
        assert_eq!(actual, content);
    }
}

#[test]
fn verified_stream_does_not_emit_bytes_past_the_declared_size() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("oversized");
    std::fs::write(&path, [0; 10]).unwrap();
    let mut emitted = 0;
    let result = stream_verified(&path, &[0; 32], 1, |bytes| {
        emitted += bytes.len();
        Ok(())
    });
    assert!(matches!(result, Err(CrabError::LfsObjectCorrupt { .. })) && emitted == 0);
}

#[test]
fn verified_stream_preserves_sink_errors() {
    let dir = tempfile::tempdir().unwrap();
    let content = b"valid content";
    let oid = Sha256::digest(content).into();
    let path = install_bytes(dir.path(), &oid, content.len() as u64, content).unwrap();
    let result = stream_verified(&path, &oid, content.len() as u64, |_| {
        Err(CrabError::Cancelled)
    });
    assert!(matches!(result, Err(CrabError::Cancelled)));
}

#[test]
fn corrupt_cached_object_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let expected = b"expected";
    let oid: [u8; 32] = Sha256::digest(expected).into();
    let path = object_path(dir.path(), &oid);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, b"corrupt!").unwrap();

    let error = read(dir.path(), &oid, expected.len() as u64).unwrap_err();

    assert!(matches!(error, CrabError::LfsObjectCorrupt { .. }));
}

#[test]
fn atomic_install_replaces_corrupt_cached_object() {
    let dir = tempfile::tempdir().unwrap();
    let content = b"correct bytes";
    let oid: [u8; 32] = Sha256::digest(content).into();
    let path = object_path(dir.path(), &oid);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"corrupt").unwrap();

    install_bytes(dir.path(), &oid, content.len() as u64, content).unwrap();

    assert_eq!(std::fs::read(path).unwrap(), content);
}
