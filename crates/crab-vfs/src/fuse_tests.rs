use super::*;

#[test]
fn final_inflight_handle_releases_forgotten_inode() {
    let inodes = Arc::new(std::sync::RwLock::new(InodeTable::new()));
    let (ino, node) = {
        let mut table = inodes.write().unwrap();
        let ino = table.get_or_alloc("held", NodeType::File);
        (ino, table.open_node(ino).unwrap())
    };
    let mut handles = HandleTable::new();
    let fh = handles.alloc_file(
        Arc::new(OpenNodePin {
            ino,
            node,
            inodes: inodes.clone(),
        }),
        true,
        false,
    );
    let inflight = handles.get_file(ino, fh).unwrap();
    inodes.write().unwrap().forget(ino, 1);
    handles.release_file(fh);
    assert!(inodes.read().unwrap().by_ino.contains_key(&ino));
    drop(inflight);
    assert!(!inodes.read().unwrap().by_ino.contains_key(&ino));
}

#[test]
fn forgetting_replaced_inode_preserves_replacement_mapping() {
    let mut inodes = InodeTable::new();
    let old = inodes.get_or_alloc("same", NodeType::File);
    let node = inodes.open_node(old).unwrap();
    inodes.detach_path("same");
    let new = inodes.get_or_alloc("same", NodeType::File);
    inodes.forget(old, 1);
    inodes.release_open(old);
    assert_eq!(
        (node.path(), inodes.ino_for_path("same")),
        (None, Some(new))
    );
}

#[test]
fn handle_is_valid_only_for_its_open_inode() {
    let inodes = Arc::new(std::sync::RwLock::new(InodeTable::new()));
    let (ino, node) = {
        let mut table = inodes.write().unwrap();
        let ino = table.get_or_alloc("file", NodeType::File);
        (ino, table.open_node(ino).unwrap())
    };
    let mut handles = HandleTable::new();
    let fh = handles.alloc_file(Arc::new(OpenNodePin { ino, node, inodes }), true, false);
    assert!(handles.get_file(ino + 1, fh).is_none());
    assert!(handles.get_file(ino, fh).is_some());
}

#[test]
fn inode_rename_updates_descendant_paths() {
    let mut inodes = InodeTable::new();
    let dir = inodes.get_or_alloc("dir-before", NodeType::Dir);
    let child = inodes.get_or_alloc("dir-before/nested/note.txt", NodeType::File);

    inodes.rename_path("dir-before", "dir-after");

    assert_eq!(inodes.get_path(dir).unwrap().as_ref(), "dir-after");
    assert_eq!(
        inodes.get_path(child).unwrap().as_ref(),
        "dir-after/nested/note.txt"
    );
}

#[test]
fn invalidation_index_targets_cached_nested_entry() {
    let inodes = Arc::new(std::sync::RwLock::new(InodeTable::new()));
    let (dir, child) = {
        let mut table = inodes.write().unwrap();
        let dir = table.get_or_alloc("models", NodeType::Dir);
        let child = table.get_or_alloc("models/delete-me.bin", NodeType::File);
        (dir, child)
    };
    let index = FuseInvalidationIndex { inodes };

    let target = index.target_for_path("models/delete-me.bin").unwrap();

    assert_eq!(target.parent.0, dir);
    assert_eq!(target.name, OsString::from("delete-me.bin"));
    assert_eq!(target.inode.map(|ino| ino.0), Some(child));
}

#[test]
fn invalidation_index_targets_negative_nested_entry() {
    let inodes = Arc::new(std::sync::RwLock::new(InodeTable::new()));
    let dir = {
        let mut table = inodes.write().unwrap();
        table.get_or_alloc("models", NodeType::Dir)
    };
    let index = FuseInvalidationIndex { inodes };

    let target = index.target_for_path("models/missing.bin").unwrap();

    assert_eq!(target.parent.0, dir);
    assert_eq!(target.name, OsString::from("missing.bin"));
    assert!(target.inode.is_none());
}

#[test]
fn read_only_open_uses_default_cache_flags() {
    assert_eq!(fopen_flags(OpenFlags(libc::O_RDONLY)), FopenFlags::empty());
}

#[test]
fn only_read_capable_open_flags_preopen_read_lease() {
    assert!(open_allows_read(OpenFlags(libc::O_RDONLY)));
    assert!(open_allows_read(OpenFlags(libc::O_RDWR)));
    assert!(!open_allows_read(OpenFlags(libc::O_WRONLY)));

    assert!(raw_open_flags_allow_read(libc::O_RDONLY));
    assert!(raw_open_flags_allow_read(libc::O_RDWR));
    assert!(!raw_open_flags_allow_read(libc::O_WRONLY));
}

#[test]
fn write_capable_open_uses_direct_io() {
    assert_eq!(
        fopen_flags(OpenFlags(libc::O_WRONLY)),
        FopenFlags::FOPEN_DIRECT_IO
    );
    assert_eq!(
        fopen_flags(OpenFlags(libc::O_RDWR)),
        FopenFlags::FOPEN_DIRECT_IO
    );
}

#[test]
fn open_truncate_requires_writable_access() {
    assert!(open_requests_truncate(OpenFlags(
        libc::O_WRONLY | libc::O_TRUNC
    )));
    assert!(open_requests_truncate(OpenFlags(
        libc::O_RDWR | libc::O_TRUNC
    )));
    assert!(!open_requests_truncate(OpenFlags(
        libc::O_RDONLY | libc::O_TRUNC
    )));
    assert!(!open_requests_truncate(OpenFlags(libc::O_WRONLY)));
}
