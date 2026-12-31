use super::*;
use tempfile::TempDir;

#[test]
fn migrate_import_requires_include_patterns() {
    let args = MigrateImportArgs {
        include: vec![],
        exclude: vec![],
        above: 0,
        dry_run: false,
        everything: false,
    };
    let result = run_migrate_import(&args);
    assert!(result.is_err());
}

#[test]
fn migrate_import_dry_run_succeeds() {
    let args = MigrateImportArgs {
        include: vec!["*.bin".into()],
        exclude: vec![],
        above: 1024,
        dry_run: true,
        everything: false,
    };
    let result = run_migrate_import(&args);
    assert!(result.is_ok());
}

#[test]
fn migrate_export_dry_run_succeeds() {
    let args = MigrateExportArgs {
        include: vec!["*.bin".into()],
        dry_run: true,
    };
    let result = run_migrate_export(&args);
    assert!(result.is_ok());
}

#[test]
fn migrate_export_requires_include_before_rewriting() {
    let args = MigrateExportArgs {
        include: vec![],
        dry_run: false,
    };
    let result = run_migrate_export(&args);
    assert!(matches!(result, Err(CrabError::Configuration { .. })));
}

#[test]
fn migrate_from_dvc_writes_parseable_crab_yaml() {
    let tmp = TempDir::new().unwrap();
    std::fs::write(
        tmp.path().join("dvc.yaml"),
        r"
stages:
  train:
    cmd: python train.py
    outs:
      - model.pkl:
          md5: 20f35e630daf44dbfa4c3f68f5399d8c
",
    )
    .unwrap();
    std::fs::write(tmp.path().join("model.pkl"), b"model").unwrap();

    let output = tmp.path().join("crab.yaml");
    run_migrate_from_dvc(Some(tmp.path()), false, Some(&output)).unwrap();

    let yaml = std::fs::read_to_string(output).unwrap();
    let workflow = crab_workflow::parse_yaml(&yaml).unwrap();
    assert!(
        workflow
            .stages
            .contains_key(&crab_workflow::StageName::parse("train").unwrap())
    );
    assert!(!migration_pointer_marker_path(tmp.path()).exists());
    assert!(
        !tmp.path()
            .join(".crab/workflow/migration")
            .read_dir()
            .unwrap()
            .any(|entry| {
                entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".pointers.")
            })
    );
}

#[test]
fn migrate_from_dvc_uses_cache_only_source_locator() {
    let tmp = TempDir::new().unwrap();
    let bytes = b"cached-model";
    let md5 = "8809ab4086400c77a1c322f42ced3ef7";
    std::fs::write(
        tmp.path().join("dvc.yaml"),
        "stages:\n  train:\n    cmd: python train.py\n",
    )
    .unwrap();
    std::fs::write(
        tmp.path().join("model.pkl.dvc"),
        format!(
            "outs:\n  - path: model.pkl\n    md5: {md5}\n    size: {}\n",
            bytes.len()
        ),
    )
    .unwrap();
    let cache = tmp
        .path()
        .join(format!(".dvc/cache/files/md5/{}/{}", &md5[..2], &md5[2..]));
    std::fs::create_dir_all(cache.parent().unwrap()).unwrap();
    std::fs::write(cache, bytes).unwrap();

    let output = tmp.path().join("crab.yaml");
    run_migrate_from_dvc(Some(tmp.path()), false, Some(&output)).unwrap();
    let journal =
        std::fs::read_to_string(tmp.path().join(".crab/workflow/migration/dvc.json")).unwrap();
    assert!(journal.contains("\"source_kind\": \"local-cache\""));
    assert!(tmp.path().join(".crab/workflow/migration/objects").is_dir());
}

#[test]
fn migration_accounts_secret_bearing_metadata_without_copying_it() {
    let tmp = TempDir::new().unwrap();
    std::fs::create_dir_all(tmp.path().join(".dvc")).unwrap();
    std::fs::write(
        tmp.path().join(".dvc/config.local"),
        "[core]\ncredential_hint = super-secret\n",
    )
    .unwrap();
    std::fs::write(
        tmp.path().join("dvc.yaml"),
        "stages:\n  train:\n    cmd: python train.py\n    outs:\n      - path: model.pkl\n        md5: 20f35e630daf44dbfa4c3f68f5399d8c\n        size: 5\n",
    )
    .unwrap();
    std::fs::write(tmp.path().join("model.pkl"), b"model").unwrap();

    run_migrate_from_dvc(Some(tmp.path()), false, None).unwrap();

    let migration_root = tmp.path().join(".crab/workflow/migration");
    let mut stack = vec![migration_root.clone()];
    while let Some(path) = stack.pop() {
        for entry in std::fs::read_dir(path).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else if path.is_file() {
                let bytes = std::fs::read(path).unwrap();
                assert!(
                    !bytes
                        .windows(b"super-secret".len())
                        .any(|window| { window == b"super-secret" })
                );
            }
        }
    }
}

#[test]
fn migrate_from_dvc_publishes_canonical_pointer_to_git_index() {
    let tmp = TempDir::new().unwrap();
    let init = Command::new("git")
        .args(["init", "-q"])
        .current_dir(tmp.path())
        .status()
        .unwrap();
    if !init.success() {
        return;
    }
    let content = b"model";
    let md5 = "20f35e630daf44dbfa4c3f68f5399d8c";
    std::fs::write(
        tmp.path().join("dvc.yaml"),
        format!(
            "stages:\n  train:\n    cmd: python train.py\n    outs:\n      - path: model.pkl\n        md5: {md5}\n        size: {}\n",
            content.len()
        ),
    )
    .unwrap();
    std::fs::write(tmp.path().join("model.pkl"), content).unwrap();

    run_migrate_from_dvc(Some(tmp.path()), false, None).unwrap();

    let indexed = Command::new("git")
        .args(["show", ":model.pkl"])
        .current_dir(tmp.path())
        .output()
        .unwrap();
    assert!(indexed.status.success());
    let pointer = Pointer::parse(&indexed.stdout).unwrap();
    assert_eq!(pointer.size, content.len() as u64);
    assert_eq!(pointer.file_hash, *blake3::hash(content).as_bytes());

    let journal: DvcMigrationJournal = serde_json::from_slice(
        &std::fs::read(tmp.path().join(".crab/workflow/migration/dvc.json")).unwrap(),
    )
    .unwrap();
    assert!(journal.git_index_published);
    assert!(!journal.safe_to_remove_dvc);
    assert!(
        journal
            .blocking_reasons
            .contains(&"dvc_remote_clean_clone_unverified".to_owned())
    );
    assert!(tmp.path().join("dvc.yaml").is_file());
}

#[test]
fn clean_clone_verification_accepts_directory_output_mode() {
    let tmp = TempDir::new().unwrap();
    let source = tmp.path().join("source");
    std::fs::create_dir_all(&source).unwrap();
    std::fs::write(source.join("member.bin"), b"member").unwrap();
    let tree = crab_workflow::hasher::hash_directory(&source, false).unwrap();
    let crab_hash = format!("b3:{}", encode_hex(&tree.hash));
    let payload = tmp
        .path()
        .join(".crab/workflow/migration/objects")
        .join(encode_hex(&tree.hash))
        .join("payload");
    std::fs::create_dir_all(payload.parent().unwrap()).unwrap();
    std::fs::rename(source, &payload).unwrap();
    let dvc_md5 = "20f35e630daf44dbfa4c3f68f5399d8c".to_owned();
    let key = format!("pointer:data:{}", dvc_md5);
    let inventory = DvcInventory {
        schema_version: crab_workflow::DVC_INVENTORY_SCHEMA_VERSION,
        metadata_files: Vec::new(),
        outputs: vec![crab_workflow::DvcOutputRecord {
            declaration: "pointer".to_owned(),
            path: "data".to_owned(),
            dvc_md5: Some(dvc_md5.clone()),
            size: Some(6),
            directory: true,
            isexec: false,
            materialized: crab_workflow::VerificationState::Verified,
            cache: crab_workflow::VerificationState::Missing,
            provenance: None,
            cache_locator: None,
            materialized_bytes: Some(6),
        }],
        remotes: Vec::new(),
        lock_records: Vec::new(),
        cache_object_count: 0,
        cache_objects: Vec::new(),
        cache_roots: Vec::new(),
        run_cache_files: Vec::new(),
        ignore_files: Vec::new(),
        fingerprint: "fingerprint".to_owned(),
        findings: Vec::new(),
        safe_to_remove_dvc: false,
    };
    let journal = DvcMigrationJournal {
        schema_version: crab_workflow::DVC_MIGRATION_JOURNAL_SCHEMA_VERSION,
        inventory_fingerprint: inventory.fingerprint.clone(),
        entries: vec![crab_workflow::DvcJournalEntry {
            key,
            source: "data".to_owned(),
            dvc_md5: Some(dvc_md5),
            crab_hash: Some(crab_hash),
            state: crab_workflow::VerificationState::Verified,
            error_code: None,
            source_kind: "working-tree".to_owned(),
            bytes: Some(6),
            provenance: None,
        }],
        blocking_reasons: Vec::new(),
        safe_to_remove_dvc: false,
        cutover_verification: None,
        git_index_published: false,
        staging_flushed: false,
        remote_verifications: BTreeMap::new(),
    };

    assert!(verify_clean_clone(tmp.path(), &inventory, &journal).is_ok());
}

#[test]
fn migration_publication_failure_restores_tracked_state() {
    let tmp = TempDir::new().unwrap();
    let init = Command::new("git")
        .args(["init", "-q"])
        .current_dir(tmp.path())
        .status()
        .unwrap();
    if !init.success() {
        return;
    }
    let content = b"model";
    let md5 = "20f35e630daf44dbfa4c3f68f5399d8c";
    std::fs::write(
        tmp.path().join("dvc.yaml"),
        format!(
            "stages:\n  train:\n    cmd: python train.py\n    outs:\n      - path: model.pkl\n        md5: {md5}\n        size: {}\n",
            content.len()
        ),
    )
    .unwrap();
    std::fs::write(tmp.path().join("model.pkl"), content).unwrap();
    std::fs::write(tmp.path().join("crab.lock"), b"prior-lock\n").unwrap();
    std::fs::write(tmp.path().join("blocked"), b"not-a-directory\n").unwrap();

    let output = tmp.path().join("blocked/crab.yaml");
    let error = run_migrate_from_dvc(Some(tmp.path()), false, Some(&output)).unwrap_err();
    assert!(matches!(
        error,
        CrabError::Io(_) | CrabError::Configuration { .. }
    ));
    assert_eq!(
        std::fs::read(tmp.path().join("crab.lock")).unwrap(),
        b"prior-lock\n"
    );
    assert!(
        !tmp.path()
            .join(".crab/workflow/migration/pointers/model.pkl")
            .exists()
    );
    let indexed = Command::new("git")
        .args(["ls-files", "--error-unmatch", "model.pkl"])
        .current_dir(tmp.path())
        .output()
        .unwrap();
    assert!(!indexed.status.success());
}

#[test]
fn migration_pointer_recovery_restores_tree_after_first_rename() {
    let tmp = TempDir::new().unwrap();
    let state = migration_state_root(tmp.path());
    fs::create_dir_all(&state).unwrap();
    let pointer_root = state.join("pointers");
    let temporary = state.join(".pointers.tmp-test");
    let backup = state.join(".pointers.backup-test");
    fs::create_dir_all(&backup).unwrap();
    fs::write(backup.join("old"), b"old").unwrap();
    fs::create_dir_all(&temporary).unwrap();
    fs::write(temporary.join("new"), b"new").unwrap();
    let marker = MigrationPointerPublication {
        schema_version: MIGRATION_POINTER_PUBLICATION_SCHEMA_VERSION,
        pointer_root: "pointers".to_owned(),
        temporary: ".pointers.tmp-test".to_owned(),
        backup: ".pointers.backup-test".to_owned(),
        phase: MigrationPointerPublicationPhase::Ready,
    };
    write_migration_pointer_marker(&migration_pointer_marker_path(tmp.path()), &marker).unwrap();

    // Simulate the process dying after pointers -> backup and before
    // temporary -> pointers.
    assert!(!pointer_root.exists());
    recover_migration_pointer_publication(tmp.path()).unwrap();
    assert_eq!(fs::read(pointer_root.join("old")).unwrap(), b"old");
    assert!(!temporary.exists());
    assert!(!backup.exists());
    assert!(!migration_pointer_marker_path(tmp.path()).exists());
}

#[test]
fn migration_pointer_recovery_keeps_new_tree_after_second_rename() {
    let tmp = TempDir::new().unwrap();
    let state = migration_state_root(tmp.path());
    fs::create_dir_all(&state).unwrap();
    let pointer_root = state.join("pointers");
    let backup = state.join(".pointers.backup-test");
    fs::create_dir_all(&pointer_root).unwrap();
    fs::write(pointer_root.join("new"), b"new").unwrap();
    fs::create_dir_all(&backup).unwrap();
    fs::write(backup.join("old"), b"old").unwrap();
    let marker = MigrationPointerPublication {
        schema_version: MIGRATION_POINTER_PUBLICATION_SCHEMA_VERSION,
        pointer_root: "pointers".to_owned(),
        temporary: ".pointers.tmp-test".to_owned(),
        backup: ".pointers.backup-test".to_owned(),
        phase: MigrationPointerPublicationPhase::Ready,
    };
    write_migration_pointer_marker(&migration_pointer_marker_path(tmp.path()), &marker).unwrap();

    recover_migration_pointer_publication(tmp.path()).unwrap();
    assert_eq!(fs::read(pointer_root.join("new")).unwrap(), b"new");
    assert!(!backup.exists());
    assert!(!migration_pointer_marker_path(tmp.path()).exists());
}

#[test]
fn remote_mapping_stays_blocked_until_destination_is_verified() {
    let mut inventory = DvcInventory {
        schema_version: crab_workflow::DVC_INVENTORY_SCHEMA_VERSION,
        metadata_files: Vec::new(),
        outputs: Vec::new(),
        remotes: vec![crab_workflow::DvcRemoteDescriptor {
            name: "origin".to_owned(),
            locator: "s3://bucket/path".to_owned(),
            scheme: "s3".to_owned(),
            default: true,
            source_config: ".dvc/config".to_owned(),
            credential_source: "environment".to_owned(),
            capability: "unmapped".to_owned(),
            destination: None,
        }],
        lock_records: Vec::new(),
        cache_object_count: 0,
        cache_objects: Vec::new(),
        cache_roots: Vec::new(),
        run_cache_files: Vec::new(),
        ignore_files: Vec::new(),
        fingerprint: "fingerprint".to_owned(),
        findings: vec![crab_workflow::DvcFinding {
            code: "dvc_remote_unmapped".to_owned(),
            source: Some("origin".to_owned()),
            detail: "mapping required".to_owned(),
            blocking: true,
        }],
        safe_to_remove_dvc: false,
    };

    apply_remote_mappings(&mut inventory, &["origin=crab://repo".to_owned()]).unwrap();

    assert_eq!(
        inventory.remotes[0].capability,
        "mapped;destination-unverified"
    );
    assert!(inventory.findings.iter().any(|finding| {
        finding.code == "dvc_remote_destination_unverified" && finding.blocking
    }));
    assert!(
        !inventory
            .findings
            .iter()
            .any(|finding| { finding.code == "dvc_remote_unmapped" })
    );
}

#[test]
fn migrate_from_dvc_rejects_checkpoint_without_partial_output() {
    let tmp = TempDir::new().unwrap();
    std::fs::write(
        tmp.path().join("dvc.yaml"),
        r"
stages:
  train:
    cmd: python train.py
    outs:
      - model.pkl:
          checkpoint: true
",
    )
    .unwrap();

    let output = tmp.path().join("crab.yaml");
    std::fs::write(&output, "sentinel\n").unwrap();

    let error = run_migrate_from_dvc(Some(tmp.path()), false, Some(&output)).unwrap_err();

    assert!(matches!(
        error,
        CrabError::Configuration { key, .. } if key == "dvc_checkpoint_unsupported"
    ));
    assert_eq!(std::fs::read_to_string(output).unwrap(), "sentinel\n");
}

#[test]
fn migrate_from_dvc_rejects_unverified_data_without_writing_yaml() {
    let tmp = TempDir::new().unwrap();
    std::fs::write(
        tmp.path().join("dvc.yaml"),
        r"
stages:
  train:
    cmd: python train.py
    outs:
      - missing.bin
",
    )
    .unwrap();

    let output = tmp.path().join("crab.yaml");
    std::fs::write(&output, "sentinel\n").unwrap();

    let error = run_migrate_from_dvc(Some(tmp.path()), false, Some(&output)).unwrap_err();

    assert!(matches!(
        error,
        CrabError::Configuration { key, .. } if key == "dvc_migration_data_unverified"
    ));
    assert_eq!(std::fs::read_to_string(output).unwrap(), "sentinel\n");
    assert!(
        tmp.path()
            .join(".crab/workflow/migration/dvc.json")
            .is_file()
    );
}

#[test]
fn format_bytes_units() {
    assert_eq!(format_bytes(500), "500 B");
    assert_eq!(format_bytes(1_048_576), "1.0 MB");
}
