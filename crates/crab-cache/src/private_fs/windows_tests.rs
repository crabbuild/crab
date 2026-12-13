use super::*;
use std::io::{Read as _, Write as _};

#[test]
fn private_root_roundtrips_and_removes_a_payload() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("cache");
    let path = root.join("objects/value");
    let mut pending = TemporaryFile::new(&root, &path).unwrap();
    pending.file.write_all(b"value").unwrap();
    pending.commit().unwrap();

    let pinned = Directory::root(&root, false).unwrap();
    let mut bytes = Vec::new();
    pinned
        .open_read(Path::new("objects/value"))
        .unwrap()
        .read_to_end(&mut bytes)
        .unwrap();
    assert_eq!(bytes, b"value");
    assert_eq!(
        pinned.remove_relative(Path::new("objects/value")).unwrap(),
        5
    );
    assert!(!path.exists());
}

#[test]
fn active_reader_prevents_payload_removal() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("cache");
    let path = root.join("objects/value");
    let mut pending = TemporaryFile::new(&root, &path).unwrap();
    pending.file.write_all(b"value").unwrap();
    pending.commit().unwrap();
    let pinned = Directory::root(&root, false).unwrap();
    let reader = pinned.open_read(Path::new("objects/value")).unwrap();

    assert!(matches!(
        pinned.remove_relative(Path::new("objects/value")),
        Err(CacheError::Io(error)) if error.kind() == io::ErrorKind::WouldBlock
    ));
    drop(reader);
    assert_eq!(
        pinned.remove_relative(Path::new("objects/value")).unwrap(),
        5
    );
}

#[test]
fn pinned_root_cannot_be_replaced() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("cache");
    let pinned = Directory::root(&root, true).unwrap();

    assert!(std::fs::rename(&root, temp.path().join("replacement")).is_err());
    drop(pinned);
    std::fs::rename(&root, temp.path().join("replacement")).unwrap();
}

#[test]
fn pinned_database_cannot_be_replaced() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("cache");
    let pinned = Directory::root(&root, true).unwrap();
    let database = open_database_at(
        &pinned,
        Path::new("catalog.sqlite"),
        DatabaseMode::Create,
        std::time::Duration::ZERO,
    )
    .unwrap();
    let path = root.join("catalog.sqlite");
    let replacement = root.join("replacement.sqlite");

    assert!(std::fs::rename(&path, &replacement).is_err());
    drop(database);
    std::fs::rename(&path, &replacement).unwrap();
}

#[test]
fn hard_linked_payload_is_rejected() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("cache");
    let path = root.join("objects/value");
    let mut pending = TemporaryFile::new(&root, &path).unwrap();
    pending.file.write_all(b"value").unwrap();
    pending.commit().unwrap();
    std::fs::hard_link(&path, root.join("second-link")).unwrap();

    assert!(matches!(
        Directory::root(&root, false)
            .unwrap()
            .open_read(Path::new("objects/value")),
        Err(CacheError::UnsafeRoot { .. })
    ));
}
