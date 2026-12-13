use super::*;
use tempfile::TempDir;

#[test]
fn inventory_redacts_credentials_and_verifies_file_cache() {
    let temp = TempDir::new().expect("tempdir");
    fs::write(temp.path().join("data.bin"), b"payload").expect("data");
    let md5 = hex_bytes(&Md5::digest(b"payload"));
    fs::create_dir_all(
        temp.path()
            .join(format!(".dvc/cache/files/md5/{}", &md5[..2])),
    )
    .expect("cache");
    fs::write(
        temp.path().join("data.bin.dvc"),
        format!("outs:\n  - md5: {md5}\n    size: 7\n    path: data.bin\n"),
    )
    .expect("pointer");
    fs::write(
        temp.path().join(".dvc/config"),
        "[core]\n    remote = origin\n[remote \"origin\"]\n    url = https://user:secret@example.test/path?token=secret\n",
    )
    .expect("config");
    fs::write(
        temp.path()
            .join(format!(".dvc/cache/files/md5/{}/{}", &md5[..2], &md5[2..])),
        b"payload",
    )
    .expect("cache object");
    let inventory = inventory_project(temp.path()).expect("inventory");
    assert_eq!(inventory.outputs.len(), 1);
    assert_eq!(inventory.cache_object_count, 1);
    assert_eq!(inventory.cache_objects.len(), 1);
    assert_eq!(
        inventory.outputs[0].materialized,
        VerificationState::Verified
    );
    assert_eq!(inventory.outputs[0].cache, VerificationState::Verified);
    assert_eq!(inventory.remotes[0].locator, "https://example.test/path");
    assert!(!inventory.remotes[0].locator.contains("secret"));
    assert!(!inventory.safe_to_remove_dvc);
}

#[test]
fn pipeline_outputs_use_dvc_lock_identities() {
    let temp = TempDir::new().expect("tempdir");
    let md5 = hex_bytes(&Md5::digest(b"payload"));
    fs::write(
        temp.path().join("dvc.yaml"),
        "stages:\n  train:\n    cmd: train\n    outs:\n      - model.bin\n",
    )
    .expect("pipeline");
    fs::write(
        temp.path().join("dvc.lock"),
        format!(
            "schema: '2.0'\nstages:\n  train:\n    outs:\n      - md5: {md5}\n        size: 7\n        path: model.bin\n"
        ),
    )
    .expect("lock");
    fs::write(temp.path().join("model.bin"), b"payload").expect("output");
    let cache = temp
        .path()
        .join(format!(".dvc/cache/files/md5/{}/{}", &md5[..2], &md5[2..]));
    fs::create_dir_all(cache.parent().expect("cache parent")).expect("cache dir");
    fs::write(cache, b"payload").expect("cache object");

    let inventory = inventory_project(temp.path()).expect("inventory");
    let output = inventory
        .outputs
        .iter()
        .find(|output| output.path == "model.bin")
        .expect("pipeline output");
    assert_eq!(output.dvc_md5.as_deref(), Some(md5.as_str()));
    assert_eq!(output.materialized, VerificationState::Verified);
    assert_eq!(output.cache, VerificationState::Verified);
    assert!(
        !inventory
            .findings
            .iter()
            .any(|finding| finding.code == "dvc_output_checksum_missing")
    );
}

#[test]
fn nested_pipeline_files_block_single_file_cutover() {
    let temp = TempDir::new().expect("tempdir");
    fs::write(temp.path().join("dvc.yaml"), "stages: {}\n").expect("root pipeline");
    fs::create_dir_all(temp.path().join("nested")).expect("nested directory");
    fs::write(
        temp.path().join("nested/dvc.yaml"),
        "stages:\n  train:\n    cmd: train\n",
    )
    .expect("nested pipeline");

    let inventory = inventory_project(temp.path()).expect("inventory");
    assert!(inventory.findings.iter().any(|finding| {
        finding.code == "dvc_multiple_pipeline_files"
            && finding.source.as_deref() == Some("nested/dvc.yaml")
            && finding.blocking
    }));
    assert!(!inventory.safe_to_remove_dvc);
}

#[test]
fn pipeline_outputs_resolve_stage_wdir_for_lock_and_materialized_data() {
    let temp = TempDir::new().expect("tempdir");
    let md5 = hex_bytes(&Md5::digest(b"payload"));
    fs::create_dir_all(temp.path().join("sub/training")).expect("working directory");
    fs::write(
        temp.path().join("sub/dvc.yaml"),
        "stages:\n  train:\n    wdir: training\n    cmd: train\n    outs:\n      - model.bin\n",
    )
    .expect("pipeline");
    fs::write(
        temp.path().join("sub/dvc.lock"),
        format!(
            "schema: '2.0'\nstages:\n  train:\n    outs:\n      - md5: {md5}\n        size: 7\n        path: model.bin\n"
        ),
    )
    .expect("lock");
    fs::write(temp.path().join("sub/training/model.bin"), b"payload").expect("output");
    let cache = temp
        .path()
        .join(format!(".dvc/cache/files/md5/{}/{}", &md5[..2], &md5[2..]));
    fs::create_dir_all(cache.parent().expect("cache parent")).expect("cache dir");
    fs::write(cache, b"payload").expect("cache object");

    let inventory = inventory_project(temp.path()).expect("inventory");
    let output = inventory
        .outputs
        .iter()
        .find(|output| output.path == "sub/training/model.bin")
        .expect("pipeline output");
    assert_eq!(output.dvc_md5.as_deref(), Some(md5.as_str()));
    assert_eq!(output.materialized, VerificationState::Verified);
    assert_eq!(output.cache, VerificationState::Verified);
    assert!(
        !inventory
            .findings
            .iter()
            .any(|finding| finding.code == "dvc_lock_output_missing")
    );
}

#[test]
fn inventory_rejects_checkpoint_outputs_before_cutover() {
    let temp = TempDir::new().expect("tempdir");
    fs::write(
        temp.path().join("dvc.yaml"),
        "stages:\n  train:\n    cmd: train\n    outs:\n      - model.bin:\n          checkpoint: true\n",
    )
    .expect("pipeline");
    fs::write(temp.path().join("model.bin"), b"payload").expect("output");

    let inventory = inventory_project(temp.path()).expect("inventory");
    assert!(
        inventory
            .findings
            .iter()
            .any(|finding| finding.code == "dvc_checkpoint_unsupported" && finding.blocking)
    );
    assert!(!inventory.safe_to_remove_dvc);
}

#[test]
fn standalone_pointer_checkpoint_is_blocking() {
    let temp = TempDir::new().expect("tempdir");
    fs::write(
        temp.path().join("model.bin.dvc"),
        "outs:\n  - path: model.bin\n    checkpoint: true\n",
    )
    .expect("pointer");
    fs::write(temp.path().join("model.bin"), b"payload").expect("output");

    let inventory = inventory_project(temp.path()).expect("inventory");
    assert!(
        inventory
            .findings
            .iter()
            .any(|finding| finding.code == "dvc_checkpoint_unsupported" && finding.blocking)
    );
    assert!(!inventory.safe_to_remove_dvc);
}

#[test]
fn inventory_blocks_unrepresentable_import_provenance() {
    let temp = TempDir::new().expect("tempdir");
    let md5 = hex_bytes(&Md5::digest(b"payload"));
    fs::write(
        temp.path().join("model.bin.dvc"),
        format!(
            "outs:\n  - path: model.bin\n    md5: {md5}\n    repo: git@github.com:example/model.git\n"
        ),
    )
    .expect("pointer");
    fs::write(temp.path().join("model.bin"), b"payload").expect("output");

    let inventory = inventory_project(temp.path()).expect("inventory");
    assert!(inventory.findings.iter().any(|finding| {
        finding.code == "dvc_import_provenance_unsupported" && finding.blocking
    }));
    assert!(inventory.outputs[0].provenance.is_none());
}

#[test]
fn inventory_preserves_nested_repo_import_provenance_and_blocks_runtime_cutover() {
    let temp = TempDir::new().expect("tempdir");
    let md5 = hex_bytes(&Md5::digest(b"payload"));
    fs::create_dir_all(temp.path().join("data")).expect("data directory");
    fs::write(temp.path().join("data/model.bin"), b"payload").expect("output");
    fs::write(
        temp.path().join("data/model.bin.dvc"),
        format!(
            "wdir: .\ndeps:\n  - path: models/model.bin\n    repo:\n      url: https://github.com/example/models.git\n      rev: main\n      rev_lock: 0123456789abcdef\nouts:\n  - path: model.bin\n    md5: {md5}\n"
        ),
    )
    .expect("pointer");

    let inventory = inventory_project(temp.path()).expect("inventory");
    let output = inventory
        .outputs
        .iter()
        .find(|output| output.path == "data/model.bin")
        .expect("import output");
    let provenance = output.provenance.as_ref().expect("nested provenance");
    assert_eq!(provenance.kind, "repo");
    assert_eq!(provenance.locator, "https://github.com/example/models.git");
    assert_eq!(provenance.revision.as_deref(), Some("main"));
    assert_eq!(provenance.source_path.as_deref(), Some("models/model.bin"));
    assert!(
        inventory.findings.iter().any(|finding| {
            finding.code == "dvc_import_runtime_unsupported" && finding.blocking
        })
    );
    assert!(!inventory.findings.iter().any(|finding| {
        finding.code == "dvc_pointer_construct_unsupported" && finding.detail.contains("deps")
    }));
    assert!(!inventory.safe_to_remove_dvc);
}

#[test]
fn inventory_blocks_nested_database_import_without_dropping_metadata() {
    let temp = TempDir::new().expect("tempdir");
    let md5 = hex_bytes(&Md5::digest(b"payload"));
    fs::write(temp.path().join("customers.csv"), b"id,name\n1,Ada\n").expect("output");
    fs::write(
        temp.path().join("customers.csv.dvc"),
        format!(
            "md5: {md5}\nfrozen: true\ndeps:\n  - db:\n      connection: analytics\n      file_format: csv\n      table: customers\nouts:\n  - path: customers.csv\n    md5: {md5}\n"
        ),
    )
    .expect("pointer");

    let inventory = inventory_project(temp.path()).expect("inventory");
    assert!(
        inventory
            .findings
            .iter()
            .any(|finding| { finding.code == "dvc_import_db_unsupported" && finding.blocking })
    );
    assert!(!inventory.findings.iter().any(|finding| {
        finding.code == "dvc_pointer_construct_unsupported" && finding.detail.contains("deps")
    }));
    assert!(!inventory.safe_to_remove_dvc);
}

#[test]
fn inventory_blocks_unknown_pointer_and_stage_constructs() {
    let temp = TempDir::new().expect("tempdir");
    fs::write(
        temp.path().join("data.bin.dvc"),
        "outs:\n  - path: data.bin\n    md5: 0123456789abcdef0123456789abcdef\n    future_output_flag: true\nunknown_pointer_field: true\n",
    )
    .expect("pointer");
    fs::write(temp.path().join("data.bin"), b"payload").expect("output");
    fs::write(
        temp.path().join("dvc.yaml"),
        "stages:\n  train:\n    cmd: train\n    future_stage_flag: true\n    outs:\n      - path: model.bin\n        future_output_flag: true\n",
    )
    .expect("pipeline");

    let inventory = inventory_project(temp.path()).expect("inventory");
    let codes = inventory
        .findings
        .iter()
        .filter(|finding| finding.blocking)
        .map(|finding| finding.code.as_str())
        .collect::<BTreeSet<_>>();
    assert!(codes.contains("dvc_pointer_construct_unsupported"));
    assert!(codes.contains("dvc_output_construct_unsupported"));
    assert!(codes.contains("dvc_stage_construct_unsupported"));
    assert!(!inventory.safe_to_remove_dvc);
}

#[test]
fn inventory_blocks_unknown_lock_constructs() {
    let temp = TempDir::new().expect("tempdir");
    fs::write(
        temp.path().join("dvc.lock"),
        "schema: '2.0'\nstages:\n  train:\n    outs:\n      - path: model.bin\n        md5: 0123456789abcdef0123456789abcdef\n        future_output_flag: true\n    future_stage_flag: true\nfuture_lock_flag: true\n",
    )
    .expect("lock");
    let inventory = inventory_project(temp.path()).expect("inventory");
    let codes = inventory
        .findings
        .iter()
        .filter(|finding| finding.blocking)
        .map(|finding| finding.code.as_str())
        .collect::<BTreeSet<_>>();
    assert!(codes.contains("dvc_lock_construct_unsupported"));
    assert!(codes.contains("dvc_lock_stage_construct_unsupported"));
    assert!(codes.contains("dvc_lock_output_construct_unsupported"));
    assert!(!inventory.safe_to_remove_dvc);
}

#[test]
fn inventory_keeps_artifact_cutover_unsafe_until_lifecycle_proof() {
    let temp = TempDir::new().expect("tempdir");
    fs::write(
        temp.path().join("dvc.yaml"),
        "artifacts:\n  model:\n    path: model.bin\nstages: {}\n",
    )
    .expect("pipeline");
    let inventory = inventory_project(temp.path()).expect("inventory");
    assert!(
        inventory
            .findings
            .iter()
            .any(|finding| { finding.code == "artifact_lifecycle_pending" && finding.blocking })
    );
}

#[test]
fn nested_pointer_paths_resolve_relative_to_the_pointer_file() {
    let temp = TempDir::new().expect("tempdir");
    let md5 = hex_bytes(&Md5::digest(b"payload"));
    fs::create_dir_all(temp.path().join("nested")).expect("nested");
    fs::write(
        temp.path().join("nested/data.bin.dvc"),
        format!("outs:\n  - md5: {md5}\n    path: data.bin\n"),
    )
    .expect("pointer");
    fs::write(temp.path().join("nested/data.bin"), b"payload").expect("output");
    let cache = temp
        .path()
        .join(format!(".dvc/cache/files/md5/{}/{}", &md5[..2], &md5[2..]));
    fs::create_dir_all(cache.parent().expect("cache parent")).expect("cache dir");
    fs::write(cache, b"payload").expect("cache object");

    let inventory = inventory_project(temp.path()).expect("inventory");
    assert_eq!(inventory.outputs[0].path, "nested/data.bin");
}

#[test]
fn journal_rejects_changed_source() {
    let inventory = DvcInventory {
        schema_version: DVC_INVENTORY_SCHEMA_VERSION,
        metadata_files: vec!["dvc.yaml".to_owned()],
        outputs: Vec::new(),
        remotes: Vec::new(),
        lock_records: Vec::new(),
        cache_object_count: 0,
        cache_objects: Vec::new(),
        cache_roots: Vec::new(),
        run_cache_files: Vec::new(),
        ignore_files: Vec::new(),
        fingerprint: "one".to_owned(),
        findings: Vec::new(),
        safe_to_remove_dvc: false,
    };
    let journal = DvcMigrationJournal::from_inventory(&inventory);
    let temp = TempDir::new().expect("tempdir");
    let path = temp.path().join("journal.json");
    journal.save_atomic(&path).expect("save");
    let error = DvcMigrationJournal::load(&path, "two").expect_err("stale source");
    assert!(error.to_string().contains("dvc_migration_source_changed"));
}

#[test]
fn journal_requires_accounting_before_cutover() {
    let inventory = DvcInventory {
        schema_version: DVC_INVENTORY_SCHEMA_VERSION,
        metadata_files: Vec::new(),
        outputs: vec![DvcOutputRecord {
            declaration: "model.dvc".to_owned(),
            path: "model.bin".to_owned(),
            dvc_md5: None,
            size: None,
            directory: false,
            isexec: false,
            materialized: VerificationState::Missing,
            cache: VerificationState::Missing,
            provenance: None,
            cache_locator: None,
            materialized_bytes: None,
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
    let mut journal = DvcMigrationJournal::from_inventory(&inventory);
    let evidence = "cd".repeat(32);
    assert!(journal.mark_cutover_verified(evidence.clone()).is_err());
    journal.entries[0].state = VerificationState::Verified;
    journal.entries[0].crab_hash = Some(format!("b3:{}", "ab".repeat(32)));
    journal.git_index_published = true;
    journal.staging_flushed = true;
    journal.blocking_reasons.clear();
    journal
        .mark_cutover_verified(evidence.clone())
        .expect("accounted entry can be cut over");
    assert!(journal.safe_to_remove_dvc);
    assert_eq!(
        journal.cutover_verification.as_deref(),
        Some(evidence.as_str())
    );
}

#[test]
fn directory_manifest_rejects_traversal() {
    let temp = TempDir::new().expect("tempdir");
    let path = temp.path().join("object.dir");
    fs::write(&path, r#"[{"relpath":"../escape","md5":"abc"}]"#).expect("manifest");
    assert!(verify_dir_manifest(&path, "abc").is_err());
}

#[test]
fn directory_manifest_rejects_cross_platform_paths_and_invalid_metadata() {
    let temp = TempDir::new().expect("tempdir");
    let path = temp.path().join("object.dir");
    fs::write(
        &path,
        r#"[{"relpath":"..\\escape","md5":"00000000000000000000000000000000","size":"7"}]"#,
    )
    .expect("manifest");
    assert!(read_dir_manifest(&path).is_err());

    fs::write(
        &path,
        r#"[{"relpath":"member","md5":"00000000000000000000000000000000","size":7,"isexec":"yes"}]"#,
    )
    .expect("manifest");
    assert!(read_dir_manifest(&path).is_err());
}

#[test]
fn cache_directory_reconstructs_members_not_manifest_bytes() {
    let temp = TempDir::new().expect("tempdir");
    let cache_root = temp.path().join("cache/files/md5");
    let member = b"payload";
    let member_md5 = hex_bytes(&Md5::digest(member));
    let manifest = format!(r#"[{{"relpath":"nested/file.txt","md5":"{member_md5}","size":7}}]"#);
    let manifest_md5 = hex_bytes(&Md5::digest(manifest.as_bytes()));
    let manifest_path = cache_root
        .join(&manifest_md5[..2])
        .join(format!("{}.dir", &manifest_md5[2..]));
    fs::create_dir_all(manifest_path.parent().unwrap()).expect("manifest parent");
    fs::write(&manifest_path, manifest).expect("manifest");
    let member_path = cache_root.join(&member_md5[..2]).join(&member_md5[2..]);
    fs::create_dir_all(member_path.parent().unwrap()).expect("member parent");
    fs::write(member_path, member).expect("member");

    let destination = temp.path().join("reconstructed");
    assert_eq!(
        materialize_cached_directory(&manifest_path, &destination).unwrap(),
        7
    );
    assert_eq!(
        fs::read(destination.join("nested/file.txt")).unwrap(),
        member
    );
    assert!(!destination.join("manifest").exists());
}
