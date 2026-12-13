use super::super::TemporaryFile;
use super::*;
use std::io::Write as _;

fn visit_files(root: &Path, visitor: &mut dyn FnMut(&Path, FileStat) -> Result<()>) -> Result<()> {
    Directory::root(root, false)?.visit_files(visitor)
}

fn fixture(root: &Path, relative: &str, data: &[u8]) {
    let mut file = TemporaryFile::new(root, &root.join(relative)).unwrap();
    file.file.write_all(data).unwrap();
    file.commit().unwrap();
}

#[test]
fn replacing_root_during_inventory_keeps_the_opened_tree() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("cache");
    fixture(&root, "objects/first", b"one");
    fixture(&root, "objects/second", b"two");
    let moved = tmp.path().join("moved");
    let mut count = 0;
    visit_files(&root, &mut |_, metadata| {
        if count == 0 {
            std::fs::rename(&root, &moved).unwrap();
            fixture(&root, "objects/first", b"replacement");
            fixture(&root, "objects/second", b"replacement");
        }
        assert_eq!(metadata.size, 3);
        count += 1;
        Ok(())
    })
    .unwrap();
    assert_eq!(count, 2);
}

#[test]
fn repeated_inventory_uses_independent_directory_cursors() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("cache");
    fixture(&root, "first", b"one");
    fixture(&root, "objects/second", b"two");
    let pinned = crate::private_fs::PinnedRoot::open(&root).unwrap();
    for _ in 0..2 {
        let mut names = Vec::new();
        pinned
            .visit_files(&mut |path, _| {
                names.push(path.to_owned());
                Ok(())
            })
            .unwrap();
        names.sort();
        assert_eq!(names, [Path::new("first"), Path::new("objects/second")]);
    }
}

#[test]
fn deletion_after_inventory_uses_the_held_root() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("cache");
    fixture(&root, "objects/first", b"old");
    let pinned = crate::private_fs::PinnedRoot::open(&root).unwrap();
    let mut names = Vec::new();
    pinned
        .visit_files(&mut |path, _| {
            names.push(path.to_owned());
            Ok(())
        })
        .unwrap();
    let moved = tmp.path().join("moved");
    std::fs::rename(&root, &moved).unwrap();
    fixture(&root, "objects/first", b"replacement");

    assert_eq!(names.len(), 1);
    assert_eq!(pinned.remove_file(&names[0]).unwrap(), 3);
    assert!(!moved.join("objects/first").exists());
    assert_eq!(
        std::fs::read(root.join("objects/first")).unwrap(),
        b"replacement"
    );
}

#[test]
fn wide_inventory_streams_every_entry() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("cache");
    for n in 0..5000 {
        fixture(&root, &format!("objects/{n}"), b"one");
    }
    let mut count = 0;
    let mut bytes = 0;
    visit_files(&root, &mut |_, metadata| {
        count += 1;
        bytes += metadata.size;
        Ok(())
    })
    .unwrap();
    assert_eq!((count, bytes), (5000, 15000));
}

#[test]
fn inventory_depth_is_bounded_without_creating_missing_roots() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("cache");
    assert!(
        matches!(visit_files(&root, &mut |_, _| Ok(())), Err(CacheError::Io(error)) if error.kind() == io::ErrorKind::NotFound)
    );
    assert!(!root.exists());
    let mut path = root.clone();
    for _ in 0..=MAX_SCAN_DEPTH {
        path.push("d");
    }
    Directory::root(&path, true).unwrap();
    assert!(
        matches!(visit_files(&root, &mut |_, _| Ok(())), Err(CacheError::Io(error)) if error.kind() == io::ErrorKind::InvalidData)
    );
}
