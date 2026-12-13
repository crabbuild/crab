use super::*;

#[test]
fn crab_to_lfs_streams_verified_content_to_local_and_remote_objects() {
    let content = bytes::Bytes::from(vec![42; 13 * 1024 * 1024]);
    for upload in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let (hydrator, pointer, _) =
            crate::cmd::lfs::block_on_runtime(crate::read::test_support::stored_file(
                &root.path().join("cache"),
                content.clone(),
                false,
            ))
            .unwrap();
        let remote = Arc::new(LfsObjectStore::new(
            crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new())),
            "lfs-migration",
        ));
        let lfs_dir = root.path().join("lfs");
        let remote_store = upload.then_some(&remote);
        let bytes =
            lfs_pointer_for_crab_content(&pointer.serialize(), &hydrator, remote_store, &lfs_dir)
                .unwrap();
        let lfs_pointer = LfsPointer::parse(&bytes).unwrap();
        assert_eq!(lfs_pointer.oid, <[u8; 32]>::from(Sha256::digest(&content)));
        assert_eq!(lfs_pointer.size, content.len() as u64);
        assert_eq!(
            crate::lfs::cache::read_pointer(&lfs_dir, &lfs_pointer)
                .unwrap()
                .unwrap(),
            content,
        );
        assert_eq!(std::fs::read_dir(lfs_dir.join("tmp")).unwrap().count(), 0);
        if upload {
            let uploaded = crate::cmd::lfs::block_on_runtime(async {
                remote.get(&lfs_pointer.oid).await.map_err(CrabError::from)
            })
            .unwrap();
            assert_eq!(uploaded, content);
        }
    }
}

#[test]
fn crab_to_lfs_rejects_invalid_content_without_publication() {
    for corrupt_origin in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let (hydrator, mut pointer, _) =
            crate::cmd::lfs::block_on_runtime(crate::read::test_support::stored_file(
                &root.path().join("cache"),
                bytes::Bytes::from_static(b"source bytes"),
                corrupt_origin,
            ))
            .unwrap();
        if !corrupt_origin {
            pointer.size -= 1;
        }
        let remote = Arc::new(LfsObjectStore::new(
            crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new())),
            "lfs-migration",
        ));
        let lfs_dir = root.path().join("lfs");
        let error =
            lfs_pointer_for_crab_content(&pointer.serialize(), &hydrator, Some(&remote), &lfs_dir)
                .unwrap_err();
        assert_eq!(error.code(), "CRAB-E0020");
        assert!(!lfs_dir.join("objects").exists());
        assert_eq!(std::fs::read_dir(lfs_dir.join("tmp")).unwrap().count(), 0);
        let published = crate::cmd::lfs::block_on_runtime(async {
            remote
                .store()
                .list_prefix(&object_store::path::Path::from("lfs-migration/"))
                .await
                .map_err(CrabError::from)
        })
        .unwrap();
        assert!(published.is_empty());
    }
}

#[test]
fn parse_size_threshold_none_returns_zero() {
    assert_eq!(parse_size_threshold(None).unwrap(), 0);
}

#[test]
fn parse_size_threshold_bytes() {
    assert_eq!(parse_size_threshold(Some("100b")).unwrap(), 100);
    assert_eq!(parse_size_threshold(Some("100")).unwrap(), 100);
}

#[test]
fn parse_size_threshold_kilobytes() {
    assert_eq!(parse_size_threshold(Some("1kb")).unwrap(), 1024);
    assert_eq!(parse_size_threshold(Some("1k")).unwrap(), 1024);
    assert_eq!(parse_size_threshold(Some("500KB")).unwrap(), 500 * 1024);
}

#[test]
fn parse_size_threshold_megabytes() {
    assert_eq!(parse_size_threshold(Some("1mb")).unwrap(), 1024 * 1024);
    assert_eq!(parse_size_threshold(Some("1m")).unwrap(), 1024 * 1024);
    assert_eq!(
        parse_size_threshold(Some("10MB")).unwrap(),
        10 * 1024 * 1024
    );
}

#[test]
fn parse_size_threshold_gigabytes() {
    assert_eq!(
        parse_size_threshold(Some("1gb")).unwrap(),
        1024 * 1024 * 1024
    );
    assert_eq!(
        parse_size_threshold(Some("2G")).unwrap(),
        2 * 1024 * 1024 * 1024
    );
}

#[test]
fn parse_size_threshold_invalid() {
    assert!(parse_size_threshold(Some("abc")).is_err());
    assert!(parse_size_threshold(Some("mb")).is_err());
}

#[test]
fn file_extension_extracts_correctly() {
    assert_eq!(file_extension("models/large.bin"), "*.bin");
    assert_eq!(file_extension("data.tar.gz"), "*.gz");
    assert_eq!(file_extension("README"), "(no extension)");
    assert_eq!(file_extension("path/to/file.psd"), "*.psd");
}

#[test]
fn format_size_display() {
    assert_eq!(format_size(500), "500 B");
    assert_eq!(format_size(1024), "1.0 KB");
    assert_eq!(format_size(1024 * 1024), "1.0 MB");
    assert_eq!(format_size(1024 * 1024 * 1024), "1.0 GB");
    assert_eq!(format_size(1536), "1.5 KB");
}

#[test]
fn parse_size_unit_accepts_si_and_iec_units() {
    assert_eq!(parse_size_unit(Some("mb")).unwrap(), Some(SizeUnit::Mb));
    assert_eq!(parse_size_unit(Some("MiB")).unwrap(), Some(SizeUnit::MiB));
    assert_eq!(parse_size_unit(None).unwrap(), None);
}

#[test]
fn parse_size_unit_rejects_unknown_units() {
    assert!(parse_size_unit(Some("pages")).is_err());
}

#[test]
fn format_size_with_unit_uses_requested_unit() {
    assert_eq!(
        format_size_with_unit(1_500_000, Some(SizeUnit::Mb)),
        "1.5 MB"
    );
    assert_eq!(
        format_size_with_unit(1_572_864, Some(SizeUnit::MiB)),
        "1.5 MiB"
    );
    assert_eq!(format_size_with_unit(42, Some(SizeUnit::B)), "42 B");
}

#[test]
fn apply_top_truncates_entries() {
    let mut entries = vec![
        MigrateInfoEntry {
            pattern: "*.bin".to_owned(),
            file_count: 3,
            total_size: 30,
        },
        MigrateInfoEntry {
            pattern: "*.psd".to_owned(),
            file_count: 2,
            total_size: 20,
        },
    ];

    let lfs_objects = limit_info_entries(&mut entries, Some(1));

    assert_eq!(entries.len(), 1);
    assert!(lfs_objects.is_none());
}

#[test]
fn migrate_info_top_defaults_to_five_regular_entries() {
    let mut entries = (0..6)
        .map(|index| MigrateInfoEntry {
            pattern: format!("*.{index}"),
            file_count: 1,
            total_size: index,
        })
        .collect::<Vec<_>>();

    let lfs_objects = limit_info_entries(&mut entries, None);

    assert_eq!(entries.len(), DEFAULT_MIGRATE_INFO_TOP);
    assert!(lfs_objects.is_none());
}

#[test]
fn migrate_info_top_keeps_lfs_objects_separate() {
    let mut entries = vec![
        MigrateInfoEntry {
            pattern: "*.bin".to_owned(),
            file_count: 3,
            total_size: 30,
        },
        MigrateInfoEntry {
            pattern: LFS_OBJECTS_PATTERN.to_owned(),
            file_count: 2,
            total_size: 200,
        },
        MigrateInfoEntry {
            pattern: "*.psd".to_owned(),
            file_count: 2,
            total_size: 20,
        },
    ];

    let lfs_objects = limit_info_entries(&mut entries, Some(1));

    assert_eq!(entries.len(), 1);
    assert_eq!(
        lfs_objects.map(|entry| entry.pattern),
        Some(LFS_OBJECTS_PATTERN.to_owned())
    );
}

#[test]
fn parse_batch_check_size_blob() {
    assert_eq!(parse_batch_check_size("abc123 blob 1048576"), Some(1048576));
}

#[test]
fn parse_batch_check_size_non_blob() {
    assert_eq!(parse_batch_check_size("abc123 tree 40"), None);
    assert_eq!(parse_batch_check_size("abc123 commit 200"), None);
}

#[test]
fn parse_batch_check_size_missing() {
    assert_eq!(parse_batch_check_size("abc123 missing"), None);
}

#[test]
fn glob_matches_wildcard_prefix() {
    let matcher = glob_matches_factory("*.bin");
    assert!(matcher("models/large.bin"));
    assert!(matcher("large.bin"));
    assert!(!matcher("large.txt"));
}

#[test]
fn glob_matches_exact_root_path() {
    let matcher = glob_matches_factory("README.md");
    assert!(matcher("README.md"));
    assert!(!matcher("docs/README.md"));
    assert!(!matcher("README.txt"));
}

#[test]
fn path_matcher_applies_include_and_exclude() {
    let matcher = PathMatcher::new(Some("*.bin"), Some("data/skip.bin"));

    assert!(matcher.matches("data/keep.bin"));
    assert!(!matcher.matches("data/skip.bin"));
    assert!(!matcher.matches("data/readme.md"));
}

#[test]
fn path_matcher_without_include_matches_everything_except_excludes() {
    let matcher = PathMatcher::new(None, Some("*.tmp"));

    assert!(matcher.matches("data/file.bin"));
    assert!(!matcher.matches("data/file.tmp"));
}

#[test]
fn path_matcher_accepts_multiple_includes_and_excludes() {
    let matcher = PathMatcher::from_patterns(
        &[
            "models/*.bin".to_owned(),
            "weights/*.safetensors".to_owned(),
        ],
        &["models/private.bin".to_owned()],
    );

    assert!(matcher.matches("models/public.bin"));
    assert!(matcher.matches("weights/latest.safetensors"));
    assert!(!matcher.matches("models/private.bin"));
    assert!(!matcher.matches("README.md"));
}

#[test]
fn import_source_size_requires_crab_pointer_when_from_crab() {
    assert_eq!(import_source_size(b"not a pointer", true), None);

    let pointer = Pointer {
        file_hash: [7u8; 32],
        size: 1234,
        shard_hint: None,
    };
    assert_eq!(import_source_size(&pointer.serialize(), true), Some(1234));
}

#[test]
fn import_source_size_skips_lfs_pointer_without_from_crab() {
    let pointer = LfsPointer {
        oid: [9u8; 32],
        size: 55,
        extensions: Vec::new(),
    };

    assert_eq!(import_source_size(&pointer.serialize(), false), None);
    assert_eq!(import_source_size(b"payload", false), Some(7));
}

#[test]
fn migrate_info_follow_counts_lfs_pointer_targets() {
    let pointer = LfsPointer {
        oid: [9u8; 32],
        size: 55,
        extensions: Vec::new(),
    };
    let mut by_ext = HashMap::new();

    add_info_entry_for_blob(
        &mut by_ext,
        "model.bin",
        pointer.serialize().len() as u64,
        Some(pointer),
        0,
        MigrateInfoPointerMode::Follow,
    );

    assert_eq!(by_ext.get("LFS Objects"), Some(&(1, 55)));
}

#[test]
fn migrate_info_no_follow_counts_pointer_blob() {
    let pointer = LfsPointer {
        oid: [9u8; 32],
        size: 55,
        extensions: Vec::new(),
    };
    let pointer_size = pointer.serialize().len() as u64;
    let mut by_ext = HashMap::new();

    add_info_entry_for_blob(
        &mut by_ext,
        "model.bin",
        pointer_size,
        Some(pointer),
        0,
        MigrateInfoPointerMode::NoFollow,
    );

    assert_eq!(by_ext.get("*.bin"), Some(&(1, pointer_size)));
}

#[test]
fn crab_tracking_lines_use_crab_filter_suffix() {
    let mut patterns = HashSet::new();
    patterns.insert("*.bin".to_owned());
    patterns.insert("README".to_owned());

    assert_eq!(
        crab_tracking_lines_for_patterns(&patterns),
        vec![
            "*.bin filter=crab diff=crab merge=crab -text",
            "README filter=crab diff=crab merge=crab -text",
        ]
    );
}

#[test]
fn export_adds_git_lfs_untrack_override() {
    let input = b"blob\nmark :1\ndata 42\n*.bin filter=lfs diff=lfs merge=lfs -text\n\
            commit refs/heads/main\nmark :2\n\
            author Test <test@test.com> 1000000000 +0000\n\
            committer Test <test@test.com> 1000000000 +0000\n\
            data 4\ntest\n\
            M 100644 :1 .gitattributes\n\n";
    let mut stream = parse_export_stream(input).unwrap();
    let mark_to_blob: HashMap<u64, usize> = stream
        .blobs
        .iter()
        .enumerate()
        .map(|(i, b)| (b.mark, i))
        .collect();

    update_gitattributes_for_export(
        &mut stream,
        "*.bin",
        "*.bin filter=lfs diff=lfs merge=lfs -text",
        &mark_to_blob,
        false,
    );

    let attrs = stream.commits[0]
        .file_ops
        .iter()
        .find_map(|op| match &op.kind {
            FileOpKind::ModifyInline { path, data, .. } if path == ".gitattributes" => {
                Some(String::from_utf8_lossy(data))
            }
            _ => None,
        })
        .unwrap();

    assert!(attrs.contains("*.bin filter=lfs diff=lfs merge=lfs -text"));
    assert!(attrs.contains("*.bin !text !filter !merge !diff"));
}

#[test]
fn export_to_crab_replaces_lfs_tracking_with_crab_tracking() {
    let input = b"blob\nmark :1\ndata 42\n*.bin filter=lfs diff=lfs merge=lfs -text\n\
            commit refs/heads/main\nmark :2\n\
            author Test <test@test.com> 1000000000 +0000\n\
            committer Test <test@test.com> 1000000000 +0000\n\
            data 4\ntest\n\
            M 100644 :1 .gitattributes\n\n";
    let mut stream = parse_export_stream(input).unwrap();
    let mark_to_blob: HashMap<u64, usize> = stream
        .blobs
        .iter()
        .enumerate()
        .map(|(i, b)| (b.mark, i))
        .collect();

    update_gitattributes_for_export(
        &mut stream,
        "*.bin",
        "*.bin filter=lfs diff=lfs merge=lfs -text",
        &mark_to_blob,
        true,
    );

    let attrs = stream.commits[0]
        .file_ops
        .iter()
        .find_map(|op| match &op.kind {
            FileOpKind::ModifyInline { path, data, .. } if path == ".gitattributes" => {
                Some(String::from_utf8_lossy(data))
            }
            _ => None,
        })
        .unwrap();

    assert!(!attrs.contains("*.bin filter=lfs diff=lfs merge=lfs -text"));
    assert!(attrs.contains("*.bin filter=crab diff=crab merge=crab -text"));
}

#[test]
fn crab_pointer_for_content_stages_bytes_idempotently() {
    let dir = tempfile::tempdir().unwrap();
    let staging = crate::cmd::lfs::block_on_runtime(async {
        StagingArea::open(dir.path().to_path_buf())
            .await
            .map_err(CrabError::from)
    })
    .unwrap();
    let content = b"history LFS content".to_vec();

    let pointer_bytes =
        crab_pointer_for_content(&staging, "models/model.bin", content.clone()).unwrap();
    let pointer = Pointer::parse(&pointer_bytes).unwrap();

    assert_eq!(pointer.file_hash, *blake3::hash(&content).as_bytes());
    assert_eq!(pointer.size, content.len() as u64);
    assert!(
        !staging
            .chunks_for_file(&MerkleHash::from(pointer.file_hash))
            .unwrap()
            .is_empty()
    );

    let second = crab_pointer_for_content(&staging, "models/model.bin", content.clone()).unwrap();
    assert_eq!(second, pointer_bytes);
}

#[test]
fn import_above_rejects_include_filter() {
    let result = validate_import_filters(&MigrateImportOptions {
        include: Some("*.bin"),
        exclude: None,
        above: Some("1mb"),
        fixup: false,
        no_rewrite: false,
        no_rewrite_files: Vec::new(),
        message: None,
        object_map: None,
        refs: MigrateRefSelection::default(),
        yes: false,
        verbose: false,
        from_crab: false,
    });

    assert!(result.is_err());
}

#[test]
fn import_above_rejects_exclude_filter() {
    let result = validate_import_filters(&MigrateImportOptions {
        include: None,
        exclude: Some("skip.bin"),
        above: Some("1mb"),
        fixup: false,
        no_rewrite: false,
        no_rewrite_files: Vec::new(),
        message: None,
        object_map: None,
        refs: MigrateRefSelection::default(),
        yes: false,
        verbose: false,
        from_crab: false,
    });

    assert!(result.is_err());
}

#[test]
fn import_defaults_to_all_paths_without_selector() {
    let result = validate_import_filters(&MigrateImportOptions {
        include: None,
        exclude: None,
        above: None,
        fixup: false,
        no_rewrite: false,
        no_rewrite_files: Vec::new(),
        message: None,
        object_map: None,
        refs: MigrateRefSelection::default(),
        yes: false,
        verbose: false,
        from_crab: false,
    });

    assert!(result.is_ok());
}

#[test]
fn import_fixup_rejects_explicit_filters() {
    let result = validate_import_filters(&MigrateImportOptions {
        include: Some("*.bin"),
        exclude: None,
        above: None,
        fixup: true,
        no_rewrite: false,
        no_rewrite_files: Vec::new(),
        message: None,
        object_map: None,
        refs: MigrateRefSelection::default(),
        yes: false,
        verbose: false,
        from_crab: false,
    });

    assert!(result.is_err());
}

#[test]
fn import_no_rewrite_requires_files() {
    let result = validate_import_no_rewrite_options(&MigrateImportOptions {
        include: None,
        exclude: None,
        above: None,
        fixup: false,
        no_rewrite: true,
        no_rewrite_files: Vec::new(),
        message: None,
        object_map: None,
        refs: MigrateRefSelection::default(),
        yes: true,
        verbose: false,
        from_crab: false,
    });

    assert!(result.is_err());
}

#[test]
fn import_no_rewrite_ignores_rewrite_filters_and_ref_selectors() {
    let result = validate_import_no_rewrite_options(&MigrateImportOptions {
        include: Some("*.bin"),
        exclude: Some("*.tmp"),
        above: Some("1b"),
        fixup: false,
        no_rewrite: true,
        no_rewrite_files: vec!["data/model.bin".to_owned()],
        message: None,
        object_map: Some("object-map.csv"),
        refs: MigrateRefSelection {
            include_refs: vec!["HEAD".to_owned()],
            skip_fetch: true,
            ..MigrateRefSelection::default()
        },
        yes: true,
        verbose: false,
        from_crab: true,
    });

    assert!(result.is_ok());
}

#[test]
fn import_no_rewrite_rejects_fixup() {
    let result = validate_import_no_rewrite_options(&MigrateImportOptions {
        include: None,
        exclude: None,
        above: None,
        fixup: true,
        no_rewrite: true,
        no_rewrite_files: vec!["data/model.bin".to_owned()],
        message: None,
        object_map: None,
        refs: MigrateRefSelection::default(),
        yes: true,
        verbose: false,
        from_crab: false,
    });

    assert!(result.is_err());
}

#[test]
fn no_rewrite_path_normalization_rejects_escaping_paths() {
    assert_eq!(
        normalize_no_rewrite_path("./data/model.bin").unwrap(),
        "data/model.bin"
    );
    assert!(normalize_no_rewrite_path("../model.bin").is_err());
    assert!(normalize_no_rewrite_path("/tmp/model.bin").is_err());
}

#[test]
fn import_fixup_matches_lfs_attrs() {
    let fixup = FixupMatcher::from_patterns(vec!["*.bin".to_owned()]);
    let matcher = PathMatcher::new(None, None);

    assert!(should_import_path(
        "data/model.bin",
        1,
        &matcher,
        0,
        Some(&fixup),
    ));
    assert!(!should_import_path(
        "data/readme.txt",
        1,
        &matcher,
        0,
        Some(&fixup),
    ));
    assert!(!should_import_path(
        ".gitattributes",
        1,
        &matcher,
        0,
        Some(&fixup),
    ));
}

#[test]
fn import_tracking_patterns_derive_from_paths() {
    let mut patterns = HashSet::new();

    add_tracking_pattern(&mut patterns, None, "data/model.bin");
    add_tracking_pattern(&mut patterns, None, "README");
    let lines = tracking_lines_for_patterns(&patterns);

    assert_eq!(
        lines,
        vec![
            "*.bin filter=lfs diff=lfs merge=lfs -text",
            "README filter=lfs diff=lfs merge=lfs -text",
        ]
    );
}

#[test]
fn revision_selection_defaults_to_current_branch() {
    let selection = build_revision_selection(
        &MigrateRefSelection::default(),
        Some("refs/heads/main".to_owned()),
    )
    .unwrap();

    assert_eq!(selection.args, vec!["refs/heads/main"]);
    assert!(!selection.all_refs);
}

#[test]
fn revision_selection_default_scope_excludes_remote_refs() {
    let selection = build_revision_selection_with_remote_refs(
        &MigrateRefSelection::default(),
        Some("refs/heads/main".to_owned()),
        &[
            "refs/remotes/origin/main".to_owned(),
            "refs/remotes/upstream/main".to_owned(),
        ],
    )
    .unwrap();

    assert_eq!(
        selection.args,
        vec![
            "refs/heads/main",
            "^refs/remotes/origin/main",
            "^refs/remotes/upstream/main",
        ]
    );
}

#[test]
fn revision_selection_branch_scope_excludes_remote_refs() {
    let selection = build_revision_selection_with_remote_refs(
        &MigrateRefSelection {
            branches: vec!["feature".to_owned()],
            ..MigrateRefSelection::default()
        },
        Some("refs/heads/main".to_owned()),
        &["refs/remotes/origin/main".to_owned()],
    )
    .unwrap();

    assert_eq!(selection.args, vec!["feature", "^refs/remotes/origin/main"]);
}

#[test]
fn revision_selection_explicit_ref_filters_do_not_add_remote_ref_exclusions() {
    let selection = build_revision_selection_with_remote_refs(
        &MigrateRefSelection {
            include_refs: vec!["refs/heads/main".to_owned()],
            ..MigrateRefSelection::default()
        },
        Some("refs/heads/current".to_owned()),
        &["refs/remotes/origin/main".to_owned()],
    )
    .unwrap();

    assert_eq!(selection.args, vec!["refs/heads/main"]);
}

#[test]
fn revision_selection_combines_branch_and_ref_filters() {
    let selection = build_revision_selection(
        &MigrateRefSelection {
            include_refs: vec!["refs/heads/release".to_owned()],
            exclude_refs: vec!["refs/remotes/origin/main".to_owned()],
            branches: vec!["main".to_owned(), "^old".to_owned()],
            ..MigrateRefSelection::default()
        },
        Some("refs/heads/current".to_owned()),
    )
    .unwrap();

    assert_eq!(
        selection.args,
        vec![
            "main",
            "refs/heads/release",
            "^old",
            "^refs/remotes/origin/main"
        ]
    );
    assert_eq!(selection.positive_refs, vec!["main", "refs/heads/release"]);
}

#[test]
fn revision_selection_all_refs_accepts_exclusions() {
    let selection = build_revision_selection(
        &MigrateRefSelection {
            everything: true,
            exclude_refs: vec!["refs/remotes/origin/main".to_owned()],
            ..MigrateRefSelection::default()
        },
        None,
    )
    .unwrap();

    assert_eq!(selection.args, vec!["--all", "^refs/remotes/origin/main"]);
    assert!(selection.all_refs);
}

#[test]
fn revision_selection_rejects_all_refs_with_positive_refs() {
    let result = build_revision_selection(
        &MigrateRefSelection {
            everything: true,
            branches: vec!["main".to_owned()],
            ..MigrateRefSelection::default()
        },
        None,
    );

    assert!(result.is_err());
}

#[test]
fn migrate_ref_selection_refreshes_remote_refs_by_default() {
    assert!(should_refresh_remote_refs(&MigrateRefSelection::default()));
}

#[test]
fn migrate_ref_selection_excludes_remote_refs_by_default() {
    assert!(should_exclude_remote_refs(&MigrateRefSelection::default()));
}

#[test]
fn migrate_ref_selection_skip_fetch_disables_remote_refresh() {
    let selection = MigrateRefSelection {
        skip_fetch: true,
        ..MigrateRefSelection::default()
    };

    assert!(!should_refresh_remote_refs(&selection));
    assert!(should_exclude_remote_refs(&selection));
}

#[test]
fn migrate_ref_selection_explicit_ref_filters_disable_remote_refresh() {
    let include = MigrateRefSelection {
        include_refs: vec!["refs/heads/main".to_owned()],
        ..MigrateRefSelection::default()
    };
    let exclude = MigrateRefSelection {
        exclude_refs: vec!["refs/remotes/origin/main".to_owned()],
        ..MigrateRefSelection::default()
    };

    assert!(!should_refresh_remote_refs(&include));
    assert!(!should_refresh_remote_refs(&exclude));
    assert!(!should_exclude_remote_refs(&include));
    assert!(!should_exclude_remote_refs(&exclude));
}

#[test]
fn migrate_ref_selection_everything_disables_remote_ref_exclusions() {
    let selection = MigrateRefSelection {
        everything: true,
        ..MigrateRefSelection::default()
    };

    assert!(!should_exclude_remote_refs(&selection));
}

#[test]
fn parse_git_remote_names_skips_blank_lines() {
    assert_eq!(
        parse_git_remote_names("origin\n\nupstream \n"),
        vec!["origin", "upstream"]
    );
}

// --- fast-export stream parsing tests ---

#[test]
fn parse_blob_section_roundtrip() {
    let input = b"blob\nmark :1\ndata 5\nhello\n";
    let stream = parse_export_stream(input).unwrap();
    assert_eq!(stream.blobs.len(), 1);
    assert_eq!(stream.blobs[0].mark, 1);
    assert_eq!(stream.blobs[0].data, b"hello");
}

#[test]
fn parse_blob_skips_original_oid() {
    let input = b"blob\nmark :1\noriginal-oid abc123\ndata 5\nhello\n";
    let stream = parse_export_stream(input).unwrap();

    assert_eq!(stream.blobs[0].data, b"hello");
}

#[test]
fn parse_commit_with_file_ops() {
    let input = b"blob\nmark :1\ndata 5\nhello\n\
            commit refs/heads/main\nmark :2\n\
            author Test <test@test.com> 1000000000 +0000\n\
            committer Test <test@test.com> 1000000000 +0000\n\
            data 4\ntest\n\
            M 100644 :1 file.txt\n\n";
    let stream = parse_export_stream(input).unwrap();
    assert_eq!(stream.blobs.len(), 1);
    assert_eq!(stream.commits.len(), 1);
    assert_eq!(stream.commits[0].mark, Some(2));
    assert_eq!(stream.commits[0].original_oid, None);
    assert_eq!(stream.commits[0].file_ops.len(), 1);
    match &stream.commits[0].file_ops[0].kind {
        FileOpKind::Modify {
            mode,
            dataref,
            path,
        } => {
            assert_eq!(mode, "100644");
            assert_eq!(dataref, ":1");
            assert_eq!(path, "file.txt");
        }
        other => panic!("expected Modify, got {other:?}"),
    }
}

#[test]
fn parse_commit_captures_original_oid_without_writing_it() {
    let input = b"blob\nmark :1\ndata 5\nhello\n\
            commit refs/heads/main\nmark :2\n\
            original-oid 1111111111111111111111111111111111111111\n\
            author Test <test@test.com> 1000000000 +0000\n\
            committer Test <test@test.com> 1000000000 +0000\n\
            data 4\ntest\n\
            M 100644 :1 file.txt\n\n";
    let stream = parse_export_stream(input).unwrap();

    assert_eq!(
        stream.commits[0].original_oid.as_deref(),
        Some("1111111111111111111111111111111111111111")
    );

    let mut output = Vec::new();
    write_stream(&mut output, &stream).unwrap();
    let text = String::from_utf8_lossy(&output);
    assert!(!text.contains("original-oid"));
}

#[test]
fn parse_inline_data_in_commit() {
    let input = b"commit refs/heads/main\nmark :1\n\
            author Test <test@test.com> 1000000000 +0000\n\
            committer Test <test@test.com> 1000000000 +0000\n\
            data 4\ntest\n\
            M 100644 inline file.txt\ndata 5\nhello\n\n";
    let stream = parse_export_stream(input).unwrap();
    assert_eq!(stream.commits.len(), 1);
    assert_eq!(stream.commits[0].file_ops.len(), 1);
    match &stream.commits[0].file_ops[0].kind {
        FileOpKind::ModifyInline { mode, path, data } => {
            assert_eq!(mode, "100644");
            assert_eq!(path, "file.txt");
            assert_eq!(data, b"hello");
        }
        other => panic!("expected ModifyInline, got {other:?}"),
    }
}

#[test]
fn parse_delete_op() {
    let input = b"commit refs/heads/main\nmark :1\n\
            author Test <test@test.com> 1000000000 +0000\n\
            committer Test <test@test.com> 1000000000 +0000\n\
            data 4\ntest\n\
            D old_file.txt\n\n";
    let stream = parse_export_stream(input).unwrap();
    assert_eq!(stream.commits[0].file_ops.len(), 1);
    match &stream.commits[0].file_ops[0].kind {
        FileOpKind::Delete { path } => {
            assert_eq!(path, "old_file.txt");
        }
        other => panic!("expected Delete, got {other:?}"),
    }
}

#[test]
fn write_stream_roundtrip() {
    let input = b"blob\nmark :1\ndata 5\nhello\n\
            commit refs/heads/main\nmark :2\n\
            author Test <test@test.com> 1000000000 +0000\n\
            committer Test <test@test.com> 1000000000 +0000\n\
            data 4\ntest\n\
            M 100644 :1 file.txt\n\n";
    let stream = parse_export_stream(input).unwrap();

    let mut output = Vec::new();
    write_stream(&mut output, &stream).unwrap();

    let output_str = String::from_utf8_lossy(&output);
    assert!(output_str.contains("blob\nmark :1\ndata 5\n"));
    assert!(output_str.contains("commit refs/heads/main"));
    assert!(output_str.contains("M 100644 :1 file.txt"));
    assert!(output_str.contains("done"));
}

#[test]
fn unquote_path_plain() {
    assert_eq!(unquote_path("file.txt"), "file.txt");
}

#[test]
fn unquote_path_quoted() {
    assert_eq!(unquote_path("\"file name.txt\""), "file name.txt");
}

#[test]
fn unquote_path_escaped() {
    assert_eq!(unquote_path("\"file\\\\name.txt\""), "file\\name.txt");
    assert_eq!(unquote_path("\"file\\nname.txt\""), "file\nname.txt");
}

#[test]
fn quote_path_plain() {
    assert_eq!(quote_path("file.txt"), "file.txt");
}

#[test]
fn quote_path_with_space() {
    assert_eq!(quote_path("file name.txt"), "\"file name.txt\"");
}

#[test]
fn find_max_mark_works() {
    let stream = ExportStream {
        order: vec![SectionRef::Blob(0), SectionRef::Commit(0)],
        blobs: vec![ExportedBlob {
            mark: 5,
            data: vec![],
        }],
        commits: vec![ExportedCommit {
            header_lines: vec![],
            mark: Some(10),
            original_oid: None,
            file_ops: vec![],
        }],
        passthroughs: vec![],
    };
    assert_eq!(find_max_mark(&stream), 10);
}

#[test]
fn write_object_map_writes_old_to_new_commit_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("object-map.csv");
    let stream = ExportStream {
        order: vec![SectionRef::Commit(0)],
        blobs: vec![],
        commits: vec![ExportedCommit {
            header_lines: vec![],
            mark: Some(2),
            original_oid: Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned()),
            file_ops: vec![],
        }],
        passthroughs: vec![],
    };
    let mut marks = HashMap::new();
    marks.insert(2, "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_owned());

    write_object_map(path.to_str().unwrap(), &stream, Some(&marks)).unwrap();

    let content = std::fs::read_to_string(path).unwrap();
    assert_eq!(
        content,
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa,bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\n"
    );
}

#[test]
fn verbose_commit_label_prefers_original_oid_then_mark() {
    let with_original = ExportedCommit {
        header_lines: Vec::new(),
        mark: Some(7),
        original_oid: Some("abcdef".to_owned()),
        file_ops: Vec::new(),
    };
    let with_mark = ExportedCommit {
        header_lines: Vec::new(),
        mark: Some(8),
        original_oid: None,
        file_ops: Vec::new(),
    };

    assert_eq!(commit_verbose_label(&with_original), "abcdef");
    assert_eq!(commit_verbose_label(&with_mark), ":8");
}

#[test]
fn is_lfs_pointer_detects_pointer() {
    let pointer_bytes = format!(
        "version https://git-lfs.github.com/spec/v1\n\
             oid sha256:0000000000000000000000000000000000000000000000000000000000000000\n\
             size 1024\n"
    );
    assert!(is_lfs_pointer(pointer_bytes.as_bytes()));
}

#[test]
fn is_lfs_pointer_rejects_non_pointer() {
    assert!(!is_lfs_pointer(b"hello world"));
}

#[test]
fn inject_gitattributes_adds_tracking_line() {
    let input = b"blob\nmark :1\ndata 5\nhello\n\
            commit refs/heads/main\nmark :2\n\
            author Test <test@test.com> 1000000000 +0000\n\
            committer Test <test@test.com> 1000000000 +0000\n\
            data 4\ntest\n\
            M 100644 :1 file.bin\n\n";
    let mut stream = parse_export_stream(input).unwrap();

    let mark_to_blob: HashMap<u64, usize> = stream
        .blobs
        .iter()
        .enumerate()
        .map(|(i, b)| (b.mark, i))
        .collect();

    let mut next_mark = find_max_mark(&stream) + 1;
    let tracking_lines = vec![
        "*.bin filter=lfs diff=lfs merge=lfs -text".to_owned(),
        "README filter=lfs diff=lfs merge=lfs -text".to_owned(),
    ];
    inject_gitattributes_for_import(&mut stream, &tracking_lines, &mark_to_blob, &mut next_mark);

    // The commit should now have a .gitattributes file op.
    let commit = &stream.commits[0];
    let attrs_op = commit.file_ops.iter().find(
        |op| matches!(&op.kind, FileOpKind::ModifyInline { path, .. } if path == ".gitattributes"),
    );
    assert!(attrs_op.is_some(), "expected .gitattributes file op");

    if let FileOpKind::ModifyInline { data, .. } = &attrs_op.unwrap().kind {
        let text = String::from_utf8_lossy(data);
        assert!(text.contains("*.bin filter=lfs diff=lfs merge=lfs -text"));
        assert!(text.contains("README filter=lfs diff=lfs merge=lfs -text"));
    }
}

#[test]
fn remove_gitattributes_strips_tracking_line() {
    let attrs_content = "*.txt text\n*.bin filter=lfs diff=lfs merge=lfs -text\n";

    // Build stream manually for this test.
    let mut stream = ExportStream {
        order: vec![SectionRef::Blob(0), SectionRef::Commit(0)],
        blobs: vec![ExportedBlob {
            mark: 1,
            data: attrs_content.as_bytes().to_vec(),
        }],
        commits: vec![ExportedCommit {
            header_lines: vec![
                "commit refs/heads/main".to_owned(),
                "mark :2".to_owned(),
                "author Test <test@test.com> 1000000000 +0000".to_owned(),
                "committer Test <test@test.com> 1000000000 +0000".to_owned(),
                "data 4".to_owned(),
                "test".to_owned(),
            ],
            mark: Some(2),
            original_oid: None,
            file_ops: vec![FileOp {
                kind: FileOpKind::Modify {
                    mode: "100644".to_owned(),
                    dataref: ":1".to_owned(),
                    path: ".gitattributes".to_owned(),
                },
            }],
        }],
        passthroughs: vec![],
    };

    let mark_to_blob: HashMap<u64, usize> = stream
        .blobs
        .iter()
        .enumerate()
        .map(|(i, b)| (b.mark, i))
        .collect();

    remove_gitattributes_for_export(
        &mut stream,
        "*.bin filter=lfs diff=lfs merge=lfs -text",
        &mark_to_blob,
    );

    // The .gitattributes op should now be inline with the line removed.
    let commit = &stream.commits[0];
    let attrs_op = commit.file_ops.iter().find(
        |op| matches!(&op.kind, FileOpKind::ModifyInline { path, .. } if path == ".gitattributes"),
    );
    assert!(attrs_op.is_some());

    if let FileOpKind::ModifyInline { data, .. } = &attrs_op.unwrap().kind {
        let text = String::from_utf8_lossy(data);
        assert!(text.contains("*.txt text"));
        assert!(!text.contains("filter=lfs"));
    }
}

#[test]
fn parse_reset_section() {
    let input = b"reset refs/heads/main\n\n";
    let stream = parse_export_stream(input).unwrap();
    assert_eq!(stream.passthroughs.len(), 1);
    assert_eq!(stream.passthroughs[0].lines[0], "reset refs/heads/main");
}

#[test]
fn parse_multiple_blobs_and_commits() {
    let input = b"blob\nmark :1\ndata 5\nhello\n\
            blob\nmark :2\ndata 5\nworld\n\
            commit refs/heads/main\nmark :3\n\
            author Test <test@test.com> 1000000000 +0000\n\
            committer Test <test@test.com> 1000000000 +0000\n\
            data 7\ncommit1\n\
            M 100644 :1 a.txt\n\
            M 100644 :2 b.txt\n\n";
    let stream = parse_export_stream(input).unwrap();
    assert_eq!(stream.blobs.len(), 2);
    assert_eq!(stream.commits.len(), 1);
    assert_eq!(stream.commits[0].file_ops.len(), 2);
}
