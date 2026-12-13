use super::*;

// --- normalize_mode tests ---

#[test]
fn dir_with_zero_perms_gets_755() {
    // Git stores directories as 0o040000 — zero permission bits.
    let mode = normalize_mode(0o040_000, NodeType::Dir);
    assert_eq!(mode, 0o040_755);
}

#[test]
fn dir_with_existing_perms_gets_at_least_755() {
    let mode = normalize_mode(0o040_700, NodeType::Dir);
    // 0o700 | 0o755 = 0o755
    assert_eq!(mode & 0o777, 0o755);
}

#[test]
fn file_with_zero_perms_gets_644() {
    let mode = normalize_mode(0o100_000, NodeType::File);
    assert_eq!(mode, 0o100_644);
}

#[test]
fn file_with_existing_perms_gets_at_least_644() {
    let mode = normalize_mode(0o100_755, NodeType::File);
    // 0o755 | 0o644 = 0o755
    assert_eq!(mode & 0o777, 0o755);
}

#[test]
fn executable_file_preserves_exec_bit() {
    let mode = normalize_mode(0o100_755, NodeType::File);
    assert_eq!(mode & 0o777, 0o755);
}

#[test]
fn overlay_file_preserves_exact_permission_bits() {
    let base = vec![];
    let overlay = vec![OverlayEntry {
        path: "private.txt".to_owned(),
        kind: OverlayKind::Modify,
        mode: 0o100_600,
        size: 1,
        mtime_ns: 1_800_000_000_000_000_000,
        node_type: NodeType::File,
    }];
    let (_dir, resolver) = temp_resolver_with_overlay(&base, overlay);
    let (mode, _size, _node_type, _mtime) = resolver.getattr("private.txt").unwrap();
    assert_eq!(mode & 0o777, 0o600);
}

#[test]
fn symlink_always_gets_120777() {
    let mode = normalize_mode(0o120_000, NodeType::Symlink);
    assert_eq!(mode, 0o120_777);
}

// --- clean_path tests ---

#[test]
fn clean_path_strips_slashes() {
    assert_eq!(clean_path("/foo/bar/"), "foo/bar");
    assert_eq!(clean_path("/"), "");
    assert_eq!(clean_path("."), "");
    assert_eq!(clean_path(""), "");
    assert_eq!(clean_path("src/main.rs"), "src/main.rs");
}

// --- immediate_child_name tests ---

#[test]
fn immediate_child_at_root() {
    assert_eq!(immediate_child_name("", "src"), "src");
    assert_eq!(immediate_child_name("", "src/main.rs"), "src");
}

#[test]
fn immediate_child_in_subdir() {
    assert_eq!(immediate_child_name("src", "src/main.rs"), "main.rs");
    assert_eq!(immediate_child_name("src", "src/utils/helper.rs"), "utils");
}

#[test]
fn immediate_child_no_match() {
    assert_eq!(immediate_child_name("docs", "src/main.rs"), "");
}

// --- ResolvedNode accessors ---

#[test]
fn resolved_node_base_accessors() {
    let node = ResolvedNode::Base(BaseNode {
        path: "src/main.rs".to_owned(),
        node_type: NodeType::File,
        mode: 0o100_644,
        object_oid: Some("abc123".to_owned()),
        pointer: None,
        size: 4096,
    });
    assert_eq!(node.size(), 4096);
    assert_eq!(node.node_type(), NodeType::File);
    assert_eq!(node.path(), "src/main.rs");
    assert!(!node.is_overlay());
}

#[test]
fn resolved_node_overlay_accessors() {
    let node = ResolvedNode::Overlay(OverlayEntry {
        path: "new_file.txt".to_owned(),
        kind: OverlayKind::Create,
        mode: 0o100_644,
        size: 100,
        mtime_ns: 1_700_000_000_000_000_000,
        node_type: NodeType::File,
    });
    assert_eq!(node.size(), 100);
    assert_eq!(node.node_type(), NodeType::File);
    assert_eq!(node.path(), "new_file.txt");
    assert!(node.is_overlay());
}

// --- FuseResolver with no overlay ---

fn make_file_node(path: &str, size: u64) -> BaseNode {
    BaseNode {
        path: path.to_owned(),
        node_type: NodeType::File,
        mode: 0o100_644,
        object_oid: Some("abcd1234".to_owned()),
        pointer: None,
        size,
    }
}

fn make_dir_node(path: &str) -> BaseNode {
    BaseNode {
        path: path.to_owned(),
        node_type: NodeType::Dir,
        mode: 0o040_000,
        object_oid: None,
        pointer: None,
        size: 0,
    }
}

fn temp_resolver(nodes: &[BaseNode]) -> (tempfile::TempDir, FuseResolver) {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("snapshot.sqlite");
    let store = SnapshotStore::open_or_create(&db_path).unwrap();
    store
        .publish_generation("aabbccdd", "refs/heads/main", nodes)
        .unwrap();
    let resolver = FuseResolver::new(
        Arc::new(store),
        None, // no overlay
        1,
        1_700_000_000, // commit time
        None,
        None,
    )
    .unwrap();
    (dir, resolver)
}

#[test]
fn live_resolver_retains_its_tree_across_new_publications() {
    let (_dir, resolver) = temp_resolver(&[make_file_node("original.txt", 50)]);
    for index in 2..=4 {
        resolver
            .snapshot
            .publish_generation(
                &format!("commit-{index}"),
                "refs/heads/main",
                &[make_file_node("replacement.txt", index)],
            )
            .unwrap();
    }
    assert_eq!(resolver.resolve_path("original.txt").unwrap().size(), 50);
}

#[test]
fn captured_view_retains_nodes_and_children_until_last_owner_exits() {
    let (_dir, resolver) = temp_resolver(&[make_file_node("original.txt", 50)]);
    let first = resolver.capture_view();
    let second = Arc::clone(&first);
    for index in 2..=4 {
        resolver
            .snapshot
            .publish_generation(
                &format!("commit-{index}"),
                "refs/heads/main",
                &[make_file_node("replacement.txt", index)],
            )
            .unwrap();
    }
    resolver.set_generation(4, 400, None, None).unwrap();
    drop(first);
    assert_eq!(
        second.head.as_ref().map(|head| head.0.as_str()),
        Some("aabbccdd")
    );
    assert_eq!(resolver.head().unwrap().0, "commit-4");
    assert_eq!(
        resolver.readdir_page_in(&second, "", None, 10).unwrap()[0].name,
        "original.txt"
    );
    drop(second);
    resolver
        .snapshot
        .publish_generation("commit-5", "refs/heads/main", &[])
        .unwrap();
    assert!(
        resolver
            .snapshot
            .get_node(1, "original.txt")
            .unwrap()
            .is_none()
            && resolver.snapshot.list_children(1, "").unwrap().is_empty()
    );
    assert!(resolver.set_generation(1, 100, None, None).is_err());
}

#[test]
fn unavailable_generation_does_not_replace_live_view() {
    let (_dir, resolver) = temp_resolver(&[make_file_node("original.txt", 50)]);
    assert!(resolver.set_generation(99, 99, None, None).is_err());
    assert_eq!(
        (resolver.generation(), resolver.commit_time()),
        (1, 1_700_000_000)
    );
}

#[test]
fn resolve_existing_file() {
    let (_dir, resolver) = temp_resolver(&[make_file_node("README.md", 50)]);
    let node = resolver.resolve_path("README.md").unwrap();
    assert_eq!(node.size(), 50);
    assert!(!node.is_overlay());
}

#[test]
fn resolve_missing_file_returns_not_found() {
    let (_dir, resolver) = temp_resolver(&[make_file_node("README.md", 50)]);
    let err = resolver.resolve_path("nonexistent").unwrap_err();
    assert!(matches!(err, CrabError::NotFound { .. }));
}

#[test]
fn resolve_strips_leading_slash() {
    let (_dir, resolver) = temp_resolver(&[make_file_node("src/main.rs", 100)]);
    let node = resolver.resolve_path("/src/main.rs").unwrap();
    assert_eq!(node.size(), 100);
}

#[test]
fn getattr_base_file_uses_commit_time() {
    let (_dir, resolver) = temp_resolver(&[make_file_node("a.txt", 42)]);
    let (mode, size, node_type, mtime) = resolver.getattr("a.txt").unwrap();
    assert_eq!(size, 42);
    assert_eq!(node_type, NodeType::File);
    assert_eq!(mtime, 1_700_000_000);
    // File mode should be normalized.
    assert_eq!(mode & 0o777, 0o644);
}

#[test]
fn getattr_preserves_unknown_blob_size_for_exact_lookup() {
    let (_dir, resolver) = temp_resolver(&[BaseNode {
        path: "a.txt".to_owned(),
        node_type: NodeType::File,
        mode: 0o100_644,
        object_oid: Some("abcd1234".to_owned()),
        pointer: None,
        size: 0,
    }]);
    let (_mode, size, node_type, _mtime) = resolver.getattr("a.txt").unwrap();
    assert_eq!(size, 0);
    assert_eq!(node_type, NodeType::File);
}

#[test]
fn readdir_returns_immediate_children() {
    let nodes = vec![
        make_dir_node("src"),
        make_file_node("src/main.rs", 100),
        make_file_node("src/lib.rs", 200),
        make_file_node("README.md", 50),
    ];
    let (_dir, resolver) = temp_resolver(&nodes);

    // Root listing.
    let root = resolver.readdir("").unwrap();
    let names: Vec<&str> = root.iter().map(|e| e.name.as_str()).collect();
    assert!(names.contains(&"src"));
    assert!(names.contains(&"README.md"));
    assert!(!names.contains(&"main.rs"));

    // Subdir listing.
    let src = resolver.readdir("src").unwrap();
    let names: Vec<&str> = src.iter().map(|e| e.name.as_str()).collect();
    assert!(names.contains(&"main.rs"));
    assert!(names.contains(&"lib.rs"));
}

#[test]
fn readdir_hides_macos_appledouble_sidecars() {
    let nodes = vec![
        make_file_node("visible.txt", 10),
        make_file_node("._visible.txt", 10),
    ];
    let overlay = vec![OverlayEntry {
        path: "._overlay.txt".to_owned(),
        kind: OverlayKind::Create,
        mode: 0o100_644,
        size: 4,
        mtime_ns: 1_700_000_000_000_000_000,
        node_type: NodeType::File,
    }];
    let (_dir, resolver) = temp_resolver_with_overlay(&nodes, overlay);

    let entries = resolver.readdir("").unwrap();
    let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
    assert!(names.contains(&"visible.txt"));
    assert!(!names.contains(&"._visible.txt"));
    assert!(!names.contains(&"._overlay.txt"));
}

#[test]
fn readdir_page_advances_across_overlay_deletion_runs() {
    let nodes = (0..130)
        .map(|index| make_file_node(&format!("file-{index:03}.bin"), 1))
        .collect::<Vec<_>>();
    let mut overlay = (0..80)
        .map(|index| OverlayEntry {
            path: format!("file-{index:03}.bin"),
            kind: OverlayKind::Delete,
            mode: 0o100_644,
            size: 0,
            mtime_ns: 0,
            node_type: NodeType::File,
        })
        .collect::<Vec<_>>();
    overlay.push(OverlayEntry {
        path: "new.bin".to_owned(),
        kind: OverlayKind::Create,
        mode: 0o100_644,
        size: 1,
        mtime_ns: 0,
        node_type: NodeType::File,
    });
    let (_dir, resolver) = temp_resolver_with_overlay(&nodes, overlay);
    let mut names = Vec::new();
    let mut after_name = None;

    loop {
        let page = resolver
            .readdir_page("", after_name.as_deref(), 32)
            .unwrap();
        let count = page.len();
        after_name = page.last().map(|entry| entry.name.clone());
        names.extend(page.into_iter().map(|entry| entry.name));
        if count < 32 {
            break;
        }
    }

    assert_eq!(names.len(), 51);
    assert_eq!(names.first().map(String::as_str), Some("file-080.bin"));
    assert_eq!(names.last().map(String::as_str), Some("new.bin"));
}

// --- FuseResolver with overlay ---

/// A simple in-memory overlay for testing.
struct TestOverlay {
    entries: Vec<OverlayEntry>,
}

impl OverlayLookup for TestOverlay {
    fn get(&self, path: &str) -> Option<OverlayEntry> {
        self.entries.iter().find(|e| e.path == path).cloned()
    }

    fn list_by_prefix(&self, parent_path: &str) -> Vec<OverlayEntry> {
        let prefix = if parent_path.is_empty() {
            String::new()
        } else {
            format!("{parent_path}/")
        };
        self.entries
            .iter()
            .filter(|e| {
                if parent_path.is_empty() {
                    // Root: any entry that doesn't have a parent is a child,
                    // or any entry at all is under root.
                    true
                } else {
                    e.path.starts_with(&prefix)
                }
            })
            .cloned()
            .collect()
    }
}

fn temp_resolver_with_overlay(
    nodes: &[BaseNode],
    overlay_entries: Vec<OverlayEntry>,
) -> (tempfile::TempDir, FuseResolver) {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("snapshot.sqlite");
    let store = SnapshotStore::open_or_create(&db_path).unwrap();
    store
        .publish_generation("aabbccdd", "refs/heads/main", nodes)
        .unwrap();
    let overlay = Arc::new(TestOverlay {
        entries: overlay_entries,
    });
    let resolver =
        FuseResolver::new(Arc::new(store), Some(overlay), 1, 1_700_000_000, None, None).unwrap();
    (dir, resolver)
}

#[test]
fn overlay_takes_precedence_over_base() {
    let base = vec![make_file_node("a.txt", 100)];
    let overlay = vec![OverlayEntry {
        path: "a.txt".to_owned(),
        kind: OverlayKind::Modify,
        mode: 0o100_644,
        size: 999,
        mtime_ns: 1_700_000_000_000_000_000,
        node_type: NodeType::File,
    }];
    let (_dir, resolver) = temp_resolver_with_overlay(&base, overlay);
    let node = resolver.resolve_path("a.txt").unwrap();
    assert!(node.is_overlay());
    assert_eq!(node.size(), 999);
}

#[test]
fn overlay_deletion_hides_base() {
    let base = vec![make_file_node("a.txt", 100)];
    let overlay = vec![OverlayEntry {
        path: "a.txt".to_owned(),
        kind: OverlayKind::Delete,
        mode: 0,
        size: 0,
        mtime_ns: 0,
        node_type: NodeType::File,
    }];
    let (_dir, resolver) = temp_resolver_with_overlay(&base, overlay);
    let err = resolver.resolve_path("a.txt").unwrap_err();
    assert!(matches!(err, CrabError::NotFound { .. }));
}

#[test]
fn overlay_create_appears_in_readdir() {
    let base = vec![make_file_node("a.txt", 100)];
    let overlay = vec![OverlayEntry {
        path: "new.txt".to_owned(),
        kind: OverlayKind::Create,
        mode: 0o100_644,
        size: 50,
        mtime_ns: 1_700_000_000_000_000_000,
        node_type: NodeType::File,
    }];
    let (_dir, resolver) = temp_resolver_with_overlay(&base, overlay);
    let entries = resolver.readdir("").unwrap();
    let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
    assert!(names.contains(&"a.txt"));
    assert!(names.contains(&"new.txt"));
}

#[test]
fn overlay_deletion_hides_in_readdir() {
    let base = vec![make_file_node("a.txt", 100), make_file_node("b.txt", 200)];
    let overlay = vec![OverlayEntry {
        path: "a.txt".to_owned(),
        kind: OverlayKind::Delete,
        mode: 0,
        size: 0,
        mtime_ns: 0,
        node_type: NodeType::File,
    }];
    let (_dir, resolver) = temp_resolver_with_overlay(&base, overlay);
    let entries = resolver.readdir("").unwrap();
    let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
    assert!(!names.contains(&"a.txt"));
    assert!(names.contains(&"b.txt"));
}

#[test]
fn getattr_overlay_uses_overlay_mtime() {
    let base = vec![make_file_node("a.txt", 100)];
    let overlay = vec![OverlayEntry {
        path: "a.txt".to_owned(),
        kind: OverlayKind::Modify,
        mode: 0o100_755,
        size: 999,
        mtime_ns: 1_800_000_000_000_000_000,
        node_type: NodeType::File,
    }];
    let (_dir, resolver) = temp_resolver_with_overlay(&base, overlay);
    let (mode, size, _node_type, mtime) = resolver.getattr("a.txt").unwrap();
    assert_eq!(size, 999);
    assert_eq!(mtime, 1_800_000_000);
    // 0o755 | 0o644 = 0o755
    assert_eq!(mode & 0o777, 0o755);
}
