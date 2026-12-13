use super::*;

fn sample_hash() -> [u8; 32] {
    let mut h = [0u8; 32];
    for (i, byte) in h.iter_mut().enumerate() {
        *byte = i as u8;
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
fn working_tree_pointer_returns_the_complete_identity() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data[1].bin");
    let pointer = sample_pointer();
    std::fs::write(&path, pointer.serialize()).unwrap();
    assert_eq!(working_tree_pointer(&path).unwrap(), Some(pointer));
}

#[test]
fn working_tree_pointer_detects_valid_pointer_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ptr.bin");
    let p = sample_pointer();
    std::fs::write(&path, p.serialize()).unwrap();
    assert!(is_working_tree_pointer(&path).unwrap());
}

#[test]
fn working_tree_pointer_rejects_large_hydrated_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("big.bin");
    std::fs::write(&path, vec![0u8; MAX_POINTER_SIZE + 1]).unwrap();
    assert!(!is_working_tree_pointer(&path).unwrap());
}

#[test]
fn working_tree_pointer_rejects_empty_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("empty");
    std::fs::write(&path, b"").unwrap();
    assert!(!is_working_tree_pointer(&path).unwrap());
}

#[test]
fn working_tree_pointer_rejects_small_non_pointer() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("readme.txt");
    std::fs::write(&path, b"hello world\n").unwrap();
    assert!(!is_working_tree_pointer(&path).unwrap());
}

#[test]
fn working_tree_pointer_returns_io_error_for_missing_file() {
    let result = is_working_tree_pointer(Path::new("/nonexistent/pointer.bin"));
    assert!(result.is_err());
}

// --- detect_hydration_state tests ---

#[test]
fn hydration_state_pointer_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ptr.bin");
    let p = sample_pointer();
    std::fs::write(&path, p.serialize()).unwrap();
    assert_eq!(
        detect_hydration_state(&path, &p).unwrap(),
        HydrationState::Pointer
    );
}

#[test]
fn hydration_state_hydrated_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data.bin");
    let p = Pointer {
        file_hash: sample_hash(),
        size: 4096,
        shard_hint: None,
    };
    // Write non-pointer content whose size matches pointer.size.
    std::fs::write(&path, vec![0xAB; 4096]).unwrap();
    assert_eq!(
        detect_hydration_state(&path, &p).unwrap(),
        HydrationState::Hydrated
    );
}

#[test]
fn hydration_state_modified_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data.bin");
    let p = Pointer {
        file_hash: sample_hash(),
        size: 4096,
        shard_hint: None,
    };
    // Write content whose size differs from pointer.size.
    std::fs::write(&path, vec![0xAB; 9999]).unwrap();
    assert_eq!(
        detect_hydration_state(&path, &p).unwrap(),
        HydrationState::Modified
    );
}

#[test]
fn hydration_state_io_error_for_missing_file() {
    let p = sample_pointer();
    let result = detect_hydration_state(Path::new("/nonexistent/data.bin"), &p);
    assert!(result.is_err());
}
