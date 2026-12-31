use super::*;
use crate::import::{EntryState, ImportEntry, Journal as ImportJournal};
use crate::metadata::manifest::{PackManifestEntry, serialize_pack_list, serialize_shard_list};
use crate::release::{
    RELEASE_MANIFEST_SCHEMA_VERSION, ReleaseCrabInventory, ReleaseLargeFile, ReleaseRefTarget,
    ReleaseRevision, ReleaseSignature, ReleaseWorkflowMetadata, ReleaseWorkflowOutput,
    ReleaseWorkflowStage,
};
use crate::workflow::journal::Journal as WorkflowJournal;
use uuid::Uuid;

type TestResult<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

fn manifest_for(path: &str, bytes: &[u8]) -> ReleaseManifest {
    manifest_for_many(&[(path, bytes)])
}

fn manifest_for_many(files: &[(&str, &[u8])]) -> ReleaseManifest {
    ReleaseManifest {
        schema_version: RELEASE_MANIFEST_SCHEMA_VERSION,
        release_id: "recover-v1".to_owned(),
        revision: ReleaseRevision {
            requested: "HEAD".to_owned(),
            commit: "0123456789012345678901234567890123456789".to_owned(),
        },
        selected_refs: Default::default(),
        crab: ReleaseCrabInventory {
            large_files: files
                .iter()
                .map(|(path, bytes)| ReleaseLargeFile {
                    path: (*path).to_owned(),
                    file_hash: format_b3_digest(*blake3::hash(bytes).as_bytes()),
                    size: bytes.len() as u64,
                    shard_hint: None,
                })
                .collect(),
        },
        workflow: ReleaseWorkflowMetadata::default(),
        signature: ReleaseSignature::default(),
    }
}

fn workflow_out(path: &str, bytes: &[u8]) -> ReleaseWorkflowOutput {
    ReleaseWorkflowOutput {
        path: path.to_owned(),
        file_hash: format_b3_digest(*blake3::hash(bytes).as_bytes()),
        size: bytes.len() as u64,
    }
}

fn write_manifest(path: &Path, manifest: &ReleaseManifest) -> TestResult {
    std::fs::write(path, serde_json::to_vec(manifest)?)?;
    Ok(())
}

fn file_index_plan_for_test(root: &Path) -> TestResult<RecoverPlanPayload> {
    let manifest = manifest_for_many(&[]);
    let manifest_path = root.join("release.json");
    write_manifest(&manifest_path, &manifest)?;
    let file_index = root.join("file-index.jsonl");
    std::fs::write(
        &file_index,
        serde_json::json!({
            "file_hash": "e".repeat(64),
            "shard_hash": "f".repeat(64),
            "path": "dataset/model.bin",
            "size": 12_u64,
        })
        .to_string(),
    )?;
    Ok(build_plan_with_sources(
        &manifest_path,
        &RecoverySourceSpec {
            file_indexes: vec![file_index],
            ..RecoverySourceSpec::default()
        },
    )?)
}

fn valid_small_pack_bytes() -> TestResult<Vec<u8>> {
    use std::io::Write as _;
    use std::process::Stdio;

    let dir = tempfile::tempdir()?;
    let init_output = Command::new("git")
        .arg("init")
        .current_dir(dir.path())
        .output()?;
    if !init_output.status.success() {
        return Err(format!(
            "git init failed: {}",
            String::from_utf8_lossy(&init_output.stderr)
        )
        .into());
    }
    std::fs::write(dir.path().join("blob.txt"), b"pack recovery fixture")?;
    let hash_output = Command::new("git")
        .args(["hash-object", "-w", "blob.txt"])
        .current_dir(dir.path())
        .output()?;
    if !hash_output.status.success() {
        return Err(format!(
            "git hash-object failed: {}",
            String::from_utf8_lossy(&hash_output.stderr)
        )
        .into());
    }
    let oid = String::from_utf8(hash_output.stdout)?;
    let mut child = Command::new("git")
        .args(["pack-objects", "--stdout"])
        .current_dir(dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    {
        let stdin = child.stdin.as_mut().ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::BrokenPipe, "git pack-objects stdin")
        })?;
        stdin.write_all(oid.trim().as_bytes())?;
        stdin.write_all(b"\n")?;
    }
    let output = child.wait_with_output()?;
    if !output.status.success() {
        return Err(format!(
            "git pack-objects failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    Ok(output.stdout)
}

fn write_cache_candidate(cache_root: &Path, bytes: &[u8]) -> TestResult<PathBuf> {
    let hash = format_b3_digest(*blake3::hash(bytes).as_bytes());
    let hex = hash.strip_prefix("b3:").unwrap_or(&hash);
    let path = cache_root
        .join("xorbs")
        .join(&hex[..2])
        .join(format!("{hex}.xorb"));
    std::fs::create_dir_all(path.parent().expect("cache candidate parent"))?;
    std::fs::write(&path, bytes)?;
    Ok(path)
}

fn test_xorb(data: &[u8]) -> TestResult<(MerkleHash, Bytes)> {
    use crab_xet::xorb::builder::{RunId, XorbBuilder};
    use crab_xet::xorb::format::Chunk;

    let chunk = Chunk::new(Bytes::copy_from_slice(data));
    let mut builder = XorbBuilder::new();
    builder.push(&chunk, RunId(0))?;
    let xorb = builder
        .finalize()?
        .pop()
        .ok_or_else(|| std::io::Error::other("xorb builder produced no xorb"))?;
    Ok((xorb.hash, xorb.bytes))
}

fn write_xorb_cache_candidate(
    cache_root: &Path,
    hash: &MerkleHash,
    bytes: &[u8],
) -> TestResult<PathBuf> {
    let hex = hash.hex();
    let path = cache_root.join("xorbs").join(&hex[..2]).join(&hex);
    std::fs::create_dir_all(path.parent().expect("xorb cache candidate parent"))?;
    std::fs::write(&path, bytes)?;
    Ok(path)
}

#[test]
fn recover_placeholder_is_non_mutating() {
    let payload = placeholder_payload(&RecoverCmd::Apply(RecoverApplyArgs {
        plan: PathBuf::from("plan.json"),
        restore_to: PathBuf::from("restore"),
        rebuild_file_index: false,
        restore_shards: false,
        restore_xorbs: false,
        restore_packs: false,
        repair_remote: false,
        remote: None,
        repair_refspec: Vec::new(),
        json: false,
    }));
    assert_eq!(payload.command, "recover.apply");
    assert_eq!(payload.operation, PlanApplyOperation::Apply);
    assert!(!payload.mutates);
    assert!(payload.idempotent_apply);
}

#[test]
fn plan_marks_matching_source_repairable() -> TestResult {
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("source");
    std::fs::create_dir(&source)?;
    let bytes = b"original model";
    std::fs::write(source.join("model.bin"), bytes)?;
    let manifest = manifest_for("model.bin", bytes);
    let manifest_path = dir.path().join("release.json");
    write_manifest(&manifest_path, &manifest)?;

    let plan = build_plan(&manifest_path, &[source])?;

    assert_eq!(plan.repairable, 1);
    assert_eq!(plan.unrecoverable, 0);
    assert_eq!(plan.items[0].state, RecoverItemState::Repairable);
    assert!(plan.items[0].candidate.is_some());
    Ok(())
}

#[test]
fn plan_marks_hash_mismatch_unrecoverable() -> TestResult {
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("source");
    std::fs::create_dir(&source)?;
    std::fs::write(source.join("model.bin"), b"wrong bytes")?;
    let manifest = manifest_for("model.bin", b"original model");
    let manifest_path = dir.path().join("release.json");
    write_manifest(&manifest_path, &manifest)?;

    let plan = build_plan(&manifest_path, &[source])?;

    assert_eq!(plan.repairable, 0);
    assert_eq!(plan.unrecoverable, 1);
    assert_eq!(plan.items[0].state, RecoverItemState::Unrecoverable);
    Ok(())
}

#[test]
fn plan_finds_local_cache_candidate() -> TestResult {
    let dir = tempfile::tempdir()?;
    let cache_root = dir.path().join("cache");
    let bytes = b"cached workflow output";
    let cache_path = write_cache_candidate(&cache_root, bytes)?;
    let manifest = manifest_for("model.bin", bytes);
    let manifest_path = dir.path().join("release.json");
    write_manifest(&manifest_path, &manifest)?;

    let plan = build_plan_with_sources(
        &manifest_path,
        &RecoverySourceSpec {
            cache_roots: vec![cache_root],
            ..RecoverySourceSpec::default()
        },
    )?;

    assert_eq!(plan.repairable, 1);
    let candidate = plan.items[0].candidate.as_ref().expect("candidate");
    assert_eq!(candidate.source_kind, RecoverCandidateKind::LocalCache);
    assert_eq!(candidate.source_path, cache_path.display().to_string());
    Ok(())
}

#[test]
fn plan_marks_replica_source_candidate() -> TestResult {
    let dir = tempfile::tempdir()?;
    let replica = dir.path().join("replica");
    std::fs::create_dir(&replica)?;
    let bytes = b"replica bytes";
    std::fs::write(replica.join("model.bin"), bytes)?;
    let manifest = manifest_for("model.bin", bytes);
    let manifest_path = dir.path().join("release.json");
    write_manifest(&manifest_path, &manifest)?;

    let plan = build_plan_with_sources(
        &manifest_path,
        &RecoverySourceSpec {
            replica_sources: vec![replica],
            ..RecoverySourceSpec::default()
        },
    )?;

    assert_eq!(plan.repairable, 1);
    let candidate = plan.items[0].candidate.as_ref().expect("candidate");
    assert_eq!(
        candidate.source_kind,
        RecoverCandidateKind::ConfiguredReplica
    );
    Ok(())
}

#[test]
fn plan_includes_import_journal_inventory() -> TestResult {
    let dir = tempfile::tempdir()?;
    let import_root = dir.path().join("import-root");
    std::fs::create_dir(&import_root)?;
    let bytes = b"imported model";
    let file_hash = *blake3::hash(bytes).as_bytes();
    std::fs::write(import_root.join("imported.bin"), bytes)?;
    let journal = ImportJournal::open(&import_root)?;
    journal.upsert_entry_batch(&[ImportEntry {
        relative_path: "imported.bin".to_owned(),
        version_id: String::new(),
        size: bytes.len() as u64,
        etag: None,
        last_modified: 1,
        is_delete_marker: false,
        state: EntryState::Staged { file_hash },
    }])?;
    drop(journal);
    let manifest = manifest_for_many(&[]);
    let manifest_path = dir.path().join("release.json");
    write_manifest(&manifest_path, &manifest)?;

    let plan = build_plan_with_sources(
        &manifest_path,
        &RecoverySourceSpec {
            import_journals: vec![import_root],
            ..RecoverySourceSpec::default()
        },
    )?;

    assert_eq!(plan.repairable, 1);
    assert_eq!(plan.items[0].path, "imported.bin");
    let candidate = plan.items[0].candidate.as_ref().expect("candidate");
    assert_eq!(candidate.source_kind, RecoverCandidateKind::ImportJournal);
    Ok(())
}

#[test]
fn plan_includes_workflow_journal_inventory() -> TestResult {
    let dir = tempfile::tempdir()?;
    let repo_root = dir.path().join("repo");
    let run_id = Uuid::now_v7();
    let journal_path = repo_root
        .join(".crab")
        .join("workflow")
        .join("runs")
        .join(run_id.to_string())
        .join("journal.db");
    std::fs::create_dir_all(repo_root.join(".crab/workflow/runs"))?;
    let bytes = b"workflow metrics";
    std::fs::write(repo_root.join("metrics.json"), bytes)?;
    let output_hash = format_b3_digest(*blake3::hash(bytes).as_bytes());
    let journal = WorkflowJournal::open(&journal_path)?;
    journal.insert_run_start(run_id, "test", "host")?;
    journal.insert_stage_start(run_id, "eval")?;
    for state in [
        StageState::Resolved,
        StageState::CacheChecked,
        StageState::Running,
        StageState::Produced,
    ] {
        journal.transition(run_id, "eval", 1, state, "{}")?;
    }
    journal.transition(
        run_id,
        "eval",
        1,
        StageState::Hashed,
        &serde_json::json!({
            "outs": [{
                "path": "metrics.json",
                "hash": output_hash,
                "size": bytes.len() as u64,
            }]
        })
        .to_string(),
    )?;
    drop(journal);
    let manifest = manifest_for_many(&[]);
    let manifest_path = dir.path().join("release.json");
    write_manifest(&manifest_path, &manifest)?;

    let plan = build_plan_with_sources(
        &manifest_path,
        &RecoverySourceSpec {
            workflow_journals: vec![journal_path],
            ..RecoverySourceSpec::default()
        },
    )?;

    assert_eq!(plan.repairable, 1);
    assert_eq!(plan.items[0].path, "metrics.json");
    let candidate = plan.items[0].candidate.as_ref().expect("candidate");
    assert_eq!(candidate.source_kind, RecoverCandidateKind::WorkflowJournal);
    Ok(())
}

#[test]
fn plan_includes_workflow_outputs_from_manifest() -> TestResult {
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("source");
    std::fs::create_dir(&source)?;
    let bytes = b"workflow output";
    std::fs::write(source.join("metrics.json"), bytes)?;
    let mut manifest = manifest_for("model.bin", b"model");
    manifest.crab.large_files.clear();
    manifest.workflow.stages.push(ReleaseWorkflowStage {
        name: "eval".to_owned(),
        stage_hash: "b3:stage".to_owned(),
        outs: vec![workflow_out("metrics.json", bytes)],
    });
    let manifest_path = dir.path().join("release.json");
    write_manifest(&manifest_path, &manifest)?;

    let plan = build_plan(&manifest_path, &[source])?;

    assert_eq!(plan.repairable, 1);
    assert_eq!(plan.items[0].path, "metrics.json");
    assert_eq!(plan.items[0].state, RecoverItemState::Repairable);
    Ok(())
}

#[test]
fn plan_includes_shard_list_inventory() -> TestResult {
    let dir = tempfile::tempdir()?;
    let manifest = manifest_for_many(&[]);
    let manifest_path = dir.path().join("release.json");
    write_manifest(&manifest_path, &manifest)?;
    let shard_hash = "a".repeat(64);
    let shard_list = dir.path().join("shards.jsonl");
    std::fs::write(
        &shard_list,
        serialize_shard_list(std::slice::from_ref(&shard_hash)),
    )?;

    let plan = build_plan_with_sources(
        &manifest_path,
        &RecoverySourceSpec {
            shard_lists: vec![shard_list.clone()],
            ..RecoverySourceSpec::default()
        },
    )?;

    assert_eq!(plan.repairable, 0);
    assert_eq!(plan.unrecoverable, 0);
    assert_eq!(plan.inventory_only, 1);
    assert_eq!(plan.items[0].item_kind, RecoverItemKind::Shard);
    assert_eq!(plan.items[0].path, format!("shard:{shard_hash}"));
    assert_eq!(plan.items[0].file_hash, format!("b3:{shard_hash}"));
    assert_eq!(plan.items[0].state, RecoverItemState::InventoryOnly);
    assert_eq!(plan.items[0].action, "restore_shard_object_or_repush");
    let metadata = plan.items[0].metadata.as_ref().expect("metadata");
    assert_eq!(
        metadata.get("source").map(String::as_str),
        Some("shard_list")
    );
    assert_eq!(
        metadata.get("shard_hash").map(String::as_str),
        Some(format!("b3:{shard_hash}").as_str())
    );
    Ok(())
}

#[test]
fn plan_marks_shard_backup_candidate_repairable() -> TestResult {
    let dir = tempfile::tempdir()?;
    let manifest = manifest_for_many(&[]);
    let manifest_path = dir.path().join("release.json");
    write_manifest(&manifest_path, &manifest)?;
    let shard_bytes = b"recoverable shard body";
    let shard_hash = blake3::hash(shard_bytes).to_hex().to_string();
    let shard_list = dir.path().join("shards.jsonl");
    std::fs::write(
        &shard_list,
        serialize_shard_list(std::slice::from_ref(&shard_hash)),
    )?;
    let backup = dir.path().join("backup");
    let shard_path = backup.join(".crab").join("shards").join(&shard_hash);
    std::fs::create_dir_all(shard_path.parent().expect("shard parent"))?;
    std::fs::write(&shard_path, shard_bytes)?;

    let plan = build_plan_with_sources(
        &manifest_path,
        &RecoverySourceSpec {
            explicit_paths: vec![backup],
            shard_lists: vec![shard_list],
            ..RecoverySourceSpec::default()
        },
    )?;

    assert_eq!(plan.repairable, 1);
    assert_eq!(plan.inventory_only, 0);
    assert_eq!(plan.items[0].item_kind, RecoverItemKind::Shard);
    assert_eq!(plan.items[0].state, RecoverItemState::Repairable);
    assert_eq!(plan.items[0].action, "restore_shard_object");
    assert_eq!(plan.items[0].size, shard_bytes.len() as u64);
    let candidate = plan.items[0].candidate.as_ref().expect("candidate");
    assert_eq!(candidate.source_path, shard_path.display().to_string());
    assert_eq!(candidate.size, shard_bytes.len() as u64);
    Ok(())
}

#[test]
fn plan_marks_xorb_cache_candidate_repairable() -> TestResult {
    let dir = tempfile::tempdir()?;
    let manifest = manifest_for_many(&[]);
    let manifest_path = dir.path().join("release.json");
    write_manifest(&manifest_path, &manifest)?;
    let (xorb_hash, xorb_bytes) = test_xorb(b"recoverable xorb body")?;
    let xorb_list = dir.path().join("xorbs.jsonl");
    std::fs::write(&xorb_list, format!("{}\n", xorb_hash.hex()))?;
    let cache_root = dir.path().join("cache");
    let xorb_path = write_xorb_cache_candidate(&cache_root, &xorb_hash, &xorb_bytes)?;

    let plan = build_plan_with_sources(
        &manifest_path,
        &RecoverySourceSpec {
            cache_roots: vec![cache_root],
            xorb_lists: vec![xorb_list],
            ..RecoverySourceSpec::default()
        },
    )?;

    assert_eq!(plan.repairable, 1);
    assert_eq!(plan.unrecoverable, 0);
    assert_eq!(plan.items[0].item_kind, RecoverItemKind::Xorb);
    assert_eq!(plan.items[0].path, format!("xorb:{}", xorb_hash.hex()));
    assert_eq!(plan.items[0].state, RecoverItemState::Repairable);
    assert_eq!(plan.items[0].action, "restore_xorb_object");
    assert_eq!(plan.items[0].size, xorb_bytes.len() as u64);
    let candidate = plan.items[0].candidate.as_ref().expect("candidate");
    assert_eq!(candidate.source_kind, RecoverCandidateKind::LocalCache);
    assert_eq!(candidate.source_path, xorb_path.display().to_string());
    Ok(())
}

#[test]
fn plan_includes_fsck_jsonl_xorb_and_shard_inventory() -> TestResult {
    let dir = tempfile::tempdir()?;
    let manifest = manifest_for_many(&[]);
    let manifest_path = dir.path().join("release.json");
    write_manifest(&manifest_path, &manifest)?;
    let (xorb_hash, xorb_bytes) = test_xorb(b"fsck recoverable xorb body")?;
    let shard_hash = "b".repeat(64);
    let fsck_jsonl = dir.path().join("fsck.jsonl");
    std::fs::write(
        &fsck_jsonl,
        format!(
            "{{\"schema\":\"fsck.event\",\"version\":\"1.0\",\"timestamp\":\"2026-04-24T18:32:18.200Z\",\"type\":\"warning\",\"data\":{{\"code\":\"fsck-missing-xorb\",\"message\":\"missing xorb\",\"path\":\"{}\"}}}}\n\
                 {{\"schema\":\"fsck.event\",\"version\":\"1.0\",\"timestamp\":\"2026-04-24T18:32:18.201Z\",\"type\":\"warning\",\"data\":{{\"code\":\"fsck-shard-list-divergence\",\"message\":\"missing shard\",\"path\":\"{}\"}}}}\n\
                 {{\"schema\":\"fsck.event\",\"version\":\"1.0\",\"timestamp\":\"2026-04-24T18:32:18.202Z\",\"type\":\"result\",\"data\":{{}}}}\n",
            xorb_hash.hex(),
            shard_hash
        ),
    )?;
    let cache_root = dir.path().join("cache");
    let xorb_path = write_xorb_cache_candidate(&cache_root, &xorb_hash, &xorb_bytes)?;

    let plan = build_plan_with_sources(
        &manifest_path,
        &RecoverySourceSpec {
            cache_roots: vec![cache_root],
            fsck_jsonl: vec![fsck_jsonl.clone()],
            ..RecoverySourceSpec::default()
        },
    )?;

    assert_eq!(plan.repairable, 1);
    assert_eq!(plan.inventory_only, 1);
    assert!(
        plan.sources
            .iter()
            .any(|source| source == &format!("fsck-jsonl:{}", fsck_jsonl.display()))
    );
    let xorb_item = plan
        .items
        .iter()
        .find(|item| item.item_kind == RecoverItemKind::Xorb)
        .expect("xorb item");
    assert_eq!(xorb_item.path, format!("xorb:{}", xorb_hash.hex()));
    assert_eq!(xorb_item.state, RecoverItemState::Repairable);
    let candidate = xorb_item.candidate.as_ref().expect("xorb candidate");
    assert_eq!(candidate.source_kind, RecoverCandidateKind::LocalCache);
    assert_eq!(candidate.source_path, xorb_path.display().to_string());
    let xorb_metadata = xorb_item.metadata.as_ref().expect("xorb metadata");
    assert_eq!(
        xorb_metadata.get("source").map(String::as_str),
        Some("fsck_jsonl")
    );
    let shard_item = plan
        .items
        .iter()
        .find(|item| item.item_kind == RecoverItemKind::Shard)
        .expect("shard item");
    assert_eq!(shard_item.path, format!("shard:{shard_hash}"));
    assert_eq!(shard_item.state, RecoverItemState::InventoryOnly);
    Ok(())
}

#[test]
fn plan_marks_corrupt_xorb_candidate_unrecoverable() -> TestResult {
    let dir = tempfile::tempdir()?;
    let manifest = manifest_for_many(&[]);
    let manifest_path = dir.path().join("release.json");
    write_manifest(&manifest_path, &manifest)?;
    let (xorb_hash, _xorb_bytes) = test_xorb(b"recoverable xorb body")?;
    let xorb_list = dir.path().join("xorbs.jsonl");
    std::fs::write(&xorb_list, format!("{}\n", xorb_hash.hex()))?;
    let cache_root = dir.path().join("cache");
    let hex = xorb_hash.hex();
    let corrupt = cache_root.join("xorbs").join(&hex[..2]).join(&hex);
    std::fs::create_dir_all(corrupt.parent().expect("corrupt xorb parent"))?;
    std::fs::write(&corrupt, b"not a valid xorb")?;

    let plan = build_plan_with_sources(
        &manifest_path,
        &RecoverySourceSpec {
            cache_roots: vec![cache_root],
            xorb_lists: vec![xorb_list],
            ..RecoverySourceSpec::default()
        },
    )?;

    assert_eq!(plan.repairable, 0);
    assert_eq!(plan.unrecoverable, 1);
    assert_eq!(plan.items[0].item_kind, RecoverItemKind::Xorb);
    assert_eq!(plan.items[0].state, RecoverItemState::Unrecoverable);
    assert!(plan.items[0].candidate.is_none());
    Ok(())
}

#[test]
fn plan_includes_pack_list_inventory() -> TestResult {
    let dir = tempfile::tempdir()?;
    let manifest = manifest_for_many(&[]);
    let manifest_path = dir.path().join("release.json");
    write_manifest(&manifest_path, &manifest)?;
    let pack_id = "c".repeat(64);
    let pack_list = dir.path().join("packs.jsonl");
    std::fs::write(
        &pack_list,
        serialize_pack_list(&[PackManifestEntry {
            pack_id: pack_id.clone(),
            size: 42,
            content_hash: pack_id.clone(),
            ref_tips: vec!["1".repeat(40)],
            object_count: 7,
        }]),
    )?;

    let plan = build_plan_with_sources(
        &manifest_path,
        &RecoverySourceSpec {
            pack_lists: vec![pack_list],
            ..RecoverySourceSpec::default()
        },
    )?;

    assert_eq!(plan.inventory_only, 1);
    assert_eq!(plan.items[0].item_kind, RecoverItemKind::Pack);
    assert_eq!(plan.items[0].path, format!("pack:{pack_id}"));
    assert_eq!(plan.items[0].file_hash, format!("b3:{pack_id}"));
    assert_eq!(plan.items[0].size, 42);
    assert_eq!(plan.items[0].state, RecoverItemState::InventoryOnly);
    assert_eq!(plan.items[0].action, "restore_pack_object_from_replica");
    let metadata = plan.items[0].metadata.as_ref().expect("metadata");
    assert_eq!(
        metadata.get("content_hash").map(String::as_str),
        Some(format!("b3:{pack_id}").as_str())
    );
    assert_eq!(metadata.get("object_count").map(String::as_str), Some("7"));
    Ok(())
}

#[test]
fn plan_marks_pack_backup_candidate_repairable() -> TestResult {
    let dir = tempfile::tempdir()?;
    let manifest = manifest_for_many(&[]);
    let manifest_path = dir.path().join("release.json");
    write_manifest(&manifest_path, &manifest)?;
    let pack_bytes = valid_small_pack_bytes()?;
    let pack_id = blake3::hash(&pack_bytes).to_hex().to_string();
    let pack_list = dir.path().join("packs.jsonl");
    std::fs::write(
        &pack_list,
        serialize_pack_list(&[PackManifestEntry {
            pack_id: pack_id.clone(),
            size: pack_bytes.len() as u64,
            content_hash: pack_id.clone(),
            ref_tips: Vec::new(),
            object_count: 1,
        }]),
    )?;
    let backup = dir.path().join("backup");
    let pack_path = backup.join("packs").join(format!("pack-{pack_id}.pack"));
    std::fs::create_dir_all(pack_path.parent().expect("pack parent"))?;
    std::fs::write(&pack_path, &pack_bytes)?;

    let plan = build_plan_with_sources(
        &manifest_path,
        &RecoverySourceSpec {
            explicit_paths: vec![backup],
            pack_lists: vec![pack_list],
            ..RecoverySourceSpec::default()
        },
    )?;

    assert_eq!(plan.repairable, 1);
    assert_eq!(plan.inventory_only, 0);
    assert_eq!(plan.items[0].item_kind, RecoverItemKind::Pack);
    assert_eq!(plan.items[0].path, format!("pack:{pack_id}"));
    assert_eq!(plan.items[0].file_hash, format!("b3:{pack_id}"));
    assert_eq!(plan.items[0].state, RecoverItemState::Repairable);
    assert_eq!(plan.items[0].action, "restore_pack_object");
    let candidate = plan.items[0].candidate.as_ref().expect("candidate");
    assert_eq!(candidate.source_path, pack_path.display().to_string());
    assert_eq!(candidate.size, pack_bytes.len() as u64);
    Ok(())
}

#[test]
fn verified_pack_candidate_synthesizes_metadata_from_plan() -> TestResult {
    let dir = tempfile::tempdir()?;
    let manifest = manifest_for_many(&[]);
    let manifest_path = dir.path().join("release.json");
    write_manifest(&manifest_path, &manifest)?;
    let pack_bytes = valid_small_pack_bytes()?;
    let pack_id = blake3::hash(&pack_bytes).to_hex().to_string();
    let pack_list = dir.path().join("packs.jsonl");
    std::fs::write(
        &pack_list,
        serialize_pack_list(&[PackManifestEntry {
            pack_id: pack_id.clone(),
            size: pack_bytes.len() as u64,
            content_hash: pack_id.clone(),
            ref_tips: Vec::new(),
            object_count: 1,
        }]),
    )?;
    let pack_path = dir.path().join(format!("pack-{pack_id}.pack"));
    std::fs::write(&pack_path, &pack_bytes)?;
    let plan = build_plan_with_sources(
        &manifest_path,
        &RecoverySourceSpec {
            explicit_paths: vec![pack_path],
            pack_lists: vec![pack_list],
            ..RecoverySourceSpec::default()
        },
    )?;

    let verified = verified_pack_restore_candidate(&plan.items[0])?.expect("verified pack");
    let metadata: crab_metadata::pack_metadata::PackMetadata =
        serde_json::from_slice(&verified.metadata)?;

    assert_eq!(verified.size, pack_bytes.len() as u64);
    assert_eq!(metadata.pack_id, pack_id);
    assert_eq!(metadata.object_count, 1);
    assert!(metadata.ref_tips.is_empty());
    Ok(())
}

#[test]
fn verified_pack_metadata_discards_oversized_sidecar() -> TestResult {
    let dir = tempfile::tempdir()?;
    let pack_id = "a".repeat(64);
    let pack_path = dir.path().join(format!("pack-{pack_id}.pack"));
    let metadata_path = pack_path.with_extension("meta");
    let oversized =
        vec![b' '; usize::try_from(crab_metadata::pack_metadata::MAX_PACK_METADATA_BYTES + 1)?];
    std::fs::write(&metadata_path, oversized)?;
    let item = RecoverPlanItem {
        item_kind: RecoverItemKind::Pack,
        path: format!("pack:{pack_id}"),
        file_hash: format!("b3:{pack_id}"),
        size: 1,
        state: RecoverItemState::Repairable,
        candidate: None,
        metadata: None,
        action: "restore_pack_object".to_owned(),
    };

    let bytes = verified_pack_metadata(&item, &pack_path, 7)?;
    let metadata = crab_metadata::pack_metadata::parse_pack_metadata(
        &bytes,
        metadata_path.to_string_lossy().as_ref(),
    )?;
    assert_eq!(metadata.pack_id, pack_id);
    assert!(metadata.ref_tips.is_empty());
    assert_eq!(metadata.object_count, 7);
    Ok(())
}

#[test]
fn plan_includes_file_index_inventory() -> TestResult {
    let dir = tempfile::tempdir()?;
    let manifest = manifest_for_many(&[]);
    let manifest_path = dir.path().join("release.json");
    write_manifest(&manifest_path, &manifest)?;
    let file_hash = "e".repeat(64);
    let shard_hash = "f".repeat(64);
    let file_index = dir.path().join("file-index.jsonl");
    std::fs::write(
        &file_index,
        serde_json::json!({
            "file_hash": file_hash,
            "shard_hash": shard_hash,
            "path": "dataset/model.bin",
            "size": 12_u64,
        })
        .to_string(),
    )?;

    let plan = build_plan_with_sources(
        &manifest_path,
        &RecoverySourceSpec {
            file_indexes: vec![file_index],
            ..RecoverySourceSpec::default()
        },
    )?;

    assert_eq!(plan.inventory_only, 1);
    assert_eq!(plan.items[0].item_kind, RecoverItemKind::FileIndex);
    assert_eq!(plan.items[0].path, "dataset/model.bin");
    assert_eq!(plan.items[0].file_hash, format!("b3:{file_hash}"));
    assert_eq!(plan.items[0].size, 12);
    assert_eq!(plan.items[0].state, RecoverItemState::InventoryOnly);
    assert_eq!(
        plan.items[0].action,
        "rebuild_file_index_after_shard_restore"
    );
    let metadata = plan.items[0].metadata.as_ref().expect("metadata");
    assert_eq!(
        metadata.get("shard_hash").map(String::as_str),
        Some(format!("b3:{shard_hash}").as_str())
    );
    Ok(())
}

#[test]
fn apply_reports_metadata_inventory_items_without_remote_repair() -> TestResult {
    let dir = tempfile::tempdir()?;
    let manifest = manifest_for_many(&[]);
    let manifest_path = dir.path().join("release.json");
    write_manifest(&manifest_path, &manifest)?;
    let shard_hash = "a".repeat(64);
    let shard_list = dir.path().join("shards.jsonl");
    std::fs::write(
        &shard_list,
        serialize_shard_list(std::slice::from_ref(&shard_hash)),
    )?;
    let plan = build_plan_with_sources(
        &manifest_path,
        &RecoverySourceSpec {
            shard_lists: vec![shard_list],
            ..RecoverySourceSpec::default()
        },
    )?;

    let result = apply_plan(&plan, &dir.path().join("restore"))?;

    assert_eq!(result.restored, 0);
    assert_eq!(result.failed, 0);
    assert_eq!(result.inventory_only, 1);
    assert_eq!(result.items[0].state, RecoverApplyState::InventoryOnly);
    assert_eq!(
        result.items[0].message.as_deref(),
        Some(
            "shard reference recorded; restore the shard object from backup or re-push original file bytes"
        )
    );
    Ok(())
}

#[test]
fn apply_reports_file_index_inventory_rebuild_action() -> TestResult {
    let dir = tempfile::tempdir()?;
    let manifest = manifest_for_many(&[]);
    let manifest_path = dir.path().join("release.json");
    write_manifest(&manifest_path, &manifest)?;
    let file_hash = "e".repeat(64);
    let shard_hash = "f".repeat(64);
    let file_index = dir.path().join("file-index.jsonl");
    std::fs::write(
        &file_index,
        serde_json::json!({
            "file_hash": file_hash,
            "shard_hash": shard_hash,
            "path": "dataset/model.bin",
            "size": 12_u64,
        })
        .to_string(),
    )?;
    let plan = build_plan_with_sources(
        &manifest_path,
        &RecoverySourceSpec {
            file_indexes: vec![file_index],
            ..RecoverySourceSpec::default()
        },
    )?;

    let result = apply_plan(&plan, &dir.path().join("restore"))?;

    assert_eq!(
        result.items[0].message.as_deref(),
        Some(
            "file-index mapping recorded; after shard objects are present, rerun with `--rebuild-file-index` or use `crab metadb rebuild`"
        )
    );
    Ok(())
}

#[test]
fn apply_marks_verified_file_index_metadata_repaired() -> TestResult {
    let dir = tempfile::tempdir()?;
    let plan = file_index_plan_for_test(dir.path())?;

    let result = apply_plan_with_repairs(
        &plan,
        &dir.path().join("restore"),
        &[Some(RecoverApplyState::MetadataRepaired)],
        None,
        None,
        None,
        None,
    )?;

    assert_eq!(result.metadata_repaired, 1);
    assert_eq!(result.inventory_only, 0);
    assert_eq!(result.failed, 0);
    assert_eq!(result.items[0].state, RecoverApplyState::MetadataRepaired);
    assert_eq!(
        result.items[0].message.as_deref(),
        Some("file-index mapping verified in file_index_db")
    );
    Ok(())
}

#[test]
fn apply_marks_unverified_file_index_metadata_repair_failed() -> TestResult {
    let dir = tempfile::tempdir()?;
    let plan = file_index_plan_for_test(dir.path())?;

    let result = apply_plan_with_repairs(
        &plan,
        &dir.path().join("restore"),
        &[Some(RecoverApplyState::Failed)],
        None,
        None,
        None,
        None,
    )?;

    assert_eq!(result.metadata_repaired, 0);
    assert_eq!(result.inventory_only, 0);
    assert_eq!(result.failed, 1);
    assert_eq!(
        result.items[0].message.as_deref(),
        Some("file-index mapping was not rebuilt from durable shard objects")
    );
    Ok(())
}

#[test]
fn apply_reports_shard_repaired_items() -> TestResult {
    let dir = tempfile::tempdir()?;
    let manifest = manifest_for_many(&[]);
    let manifest_path = dir.path().join("release.json");
    write_manifest(&manifest_path, &manifest)?;
    let shard_bytes = b"remote shard repair body";
    let shard_hash = blake3::hash(shard_bytes).to_hex().to_string();
    let shard_list = dir.path().join("shards.jsonl");
    std::fs::write(
        &shard_list,
        serialize_shard_list(std::slice::from_ref(&shard_hash)),
    )?;
    let backup = dir.path().join("backup");
    let shard_path = backup.join(".crab").join("shards").join(&shard_hash);
    std::fs::create_dir_all(shard_path.parent().expect("shard parent"))?;
    std::fs::write(shard_path, shard_bytes)?;
    let plan = build_plan_with_sources(
        &manifest_path,
        &RecoverySourceSpec {
            explicit_paths: vec![backup],
            shard_lists: vec![shard_list],
            ..RecoverySourceSpec::default()
        },
    )?;
    let shard_repair = ShardRestoreResult {
        item_repaired: vec![true],
        shards: 1,
        bytes: shard_bytes.len() as u64,
    };

    let result = apply_plan_with_repairs(
        &plan,
        &dir.path().join("restore"),
        &[None],
        Some(&shard_repair),
        None,
        None,
        None,
    )?;

    assert_eq!(result.shards_repaired, 1);
    assert_eq!(result.shard_bytes_repaired, shard_bytes.len() as u64);
    assert_eq!(result.inventory_only, 0);
    assert_eq!(result.items[0].state, RecoverApplyState::ShardRepaired);
    assert_eq!(
        result.items[0].message.as_deref(),
        Some("shard object restored to remote storage")
    );
    Ok(())
}

#[test]
fn apply_reports_xorb_repaired_items() -> TestResult {
    let dir = tempfile::tempdir()?;
    let manifest = manifest_for_many(&[]);
    let manifest_path = dir.path().join("release.json");
    write_manifest(&manifest_path, &manifest)?;
    let (xorb_hash, xorb_bytes) = test_xorb(b"remote xorb repair body")?;
    let xorb_list = dir.path().join("xorbs.jsonl");
    std::fs::write(&xorb_list, format!("{}\n", xorb_hash.hex()))?;
    let backup = dir.path().join("backup");
    let xorb_path = backup.join(".crab").join("xorbs").join(xorb_hash.hex());
    std::fs::create_dir_all(xorb_path.parent().expect("xorb parent"))?;
    std::fs::write(xorb_path, &xorb_bytes)?;
    let plan = build_plan_with_sources(
        &manifest_path,
        &RecoverySourceSpec {
            explicit_paths: vec![backup],
            xorb_lists: vec![xorb_list],
            ..RecoverySourceSpec::default()
        },
    )?;
    let xorb_repair = XorbRestoreResult {
        item_repaired: vec![true],
        xorbs: 1,
        bytes: xorb_bytes.len() as u64,
    };

    let result = apply_plan_with_repairs(
        &plan,
        &dir.path().join("restore"),
        &[None],
        None,
        Some(&xorb_repair),
        None,
        None,
    )?;

    assert_eq!(result.xorbs_repaired, 1);
    assert_eq!(result.xorb_bytes_repaired, xorb_bytes.len() as u64);
    assert_eq!(result.inventory_only, 0);
    assert_eq!(result.items[0].state, RecoverApplyState::XorbRepaired);
    assert_eq!(
        result.items[0].message.as_deref(),
        Some("xorb object restored to remote storage")
    );
    Ok(())
}

#[test]
fn verified_xorb_restore_candidate_rejects_changed_candidate() -> TestResult {
    let dir = tempfile::tempdir()?;
    let manifest = manifest_for_many(&[]);
    let manifest_path = dir.path().join("release.json");
    write_manifest(&manifest_path, &manifest)?;
    let (xorb_hash, xorb_bytes) = test_xorb(b"remote xorb repair body")?;
    let xorb_list = dir.path().join("xorbs.jsonl");
    std::fs::write(&xorb_list, format!("{}\n", xorb_hash.hex()))?;
    let backup = dir.path().join("backup");
    let xorb_path = backup.join(".crab").join("xorbs").join(xorb_hash.hex());
    std::fs::create_dir_all(xorb_path.parent().expect("xorb parent"))?;
    std::fs::write(&xorb_path, &xorb_bytes)?;
    let plan = build_plan_with_sources(
        &manifest_path,
        &RecoverySourceSpec {
            explicit_paths: vec![backup],
            xorb_lists: vec![xorb_list],
            ..RecoverySourceSpec::default()
        },
    )?;
    std::fs::write(&xorb_path, b"changed bytes")?;

    let err = verified_xorb_restore_candidate(&plan.items[0])
        .expect_err("changed xorb candidate must fail apply-time verification");

    assert!(matches!(err, CrabError::Configuration { .. }));
    Ok(())
}

#[test]
fn apply_reports_pack_repaired_items() -> TestResult {
    let dir = tempfile::tempdir()?;
    let manifest = manifest_for_many(&[]);
    let manifest_path = dir.path().join("release.json");
    write_manifest(&manifest_path, &manifest)?;
    let pack_bytes = valid_small_pack_bytes()?;
    let pack_id = blake3::hash(&pack_bytes).to_hex().to_string();
    let pack_list = dir.path().join("packs.jsonl");
    std::fs::write(
        &pack_list,
        serialize_pack_list(&[PackManifestEntry {
            pack_id: pack_id.clone(),
            size: pack_bytes.len() as u64,
            content_hash: pack_id,
            ref_tips: Vec::new(),
            object_count: 1,
        }]),
    )?;
    let backup = dir.path().join("backup");
    let pack_path = backup
        .join("packs")
        .join(format!("pack-{}.pack", blake3::hash(&pack_bytes).to_hex()));
    std::fs::create_dir_all(pack_path.parent().expect("pack parent"))?;
    std::fs::write(pack_path, &pack_bytes)?;
    let plan = build_plan_with_sources(
        &manifest_path,
        &RecoverySourceSpec {
            explicit_paths: vec![backup],
            pack_lists: vec![pack_list],
            ..RecoverySourceSpec::default()
        },
    )?;
    let pack_repair = PackRestoreResult {
        item_repaired: vec![true],
        packs: 1,
        bytes: pack_bytes.len() as u64,
    };

    let result = apply_plan_with_repairs(
        &plan,
        &dir.path().join("restore"),
        &[None],
        None,
        None,
        Some(&pack_repair),
        None,
    )?;

    assert_eq!(result.packs_repaired, 1);
    assert_eq!(result.pack_bytes_repaired, pack_bytes.len() as u64);
    assert_eq!(result.inventory_only, 0);
    assert_eq!(result.items[0].state, RecoverApplyState::PackRepaired);
    assert_eq!(
        result.items[0].message.as_deref(),
        Some("pack object restored to remote storage")
    );
    Ok(())
}

#[test]
fn remote_repair_refspecs_select_manifest_branch_refs() -> TestResult {
    let commit = "0123456789012345678901234567890123456789";
    let mut manifest = manifest_for_many(&[]);
    manifest.revision.commit = commit.to_owned();
    manifest.selected_refs.insert(
        "refs/heads/main".to_owned(),
        ReleaseRefTarget {
            oid: commit.to_owned(),
            peeled_oid: None,
        },
    );
    manifest.selected_refs.insert(
        "refs/tags/v1".to_owned(),
        ReleaseRefTarget {
            oid: "a".repeat(40),
            peeled_oid: Some(commit.to_owned()),
        },
    );
    let args = RecoverApplyArgs {
        plan: PathBuf::from("plan.json"),
        restore_to: PathBuf::from("restore"),
        rebuild_file_index: false,
        restore_shards: false,
        restore_xorbs: false,
        restore_packs: false,
        repair_remote: true,
        remote: None,
        repair_refspec: Vec::new(),
        json: false,
    };

    let refspecs = remote_repair_refspecs(&args, &manifest)?;

    assert_eq!(refspecs, vec!["refs/heads/main:refs/heads/main"]);
    Ok(())
}

#[test]
fn remote_repair_refspecs_allow_explicit_branch_override() -> TestResult {
    let manifest = manifest_for_many(&[]);
    let args = RecoverApplyArgs {
        plan: PathBuf::from("plan.json"),
        restore_to: PathBuf::from("restore"),
        rebuild_file_index: false,
        restore_shards: false,
        restore_xorbs: false,
        restore_packs: false,
        repair_remote: true,
        remote: Some("backup".to_owned()),
        repair_refspec: vec!["repair:refs/heads/main".to_owned()],
        json: false,
    };

    let refspecs = remote_repair_refspecs(&args, &manifest)?;

    assert_eq!(refspecs, vec!["repair:refs/heads/main"]);
    Ok(())
}

#[test]
fn normalized_repair_refspec_rejects_tags() {
    let err = normalized_repair_refspec_src("refs/tags/v1:refs/tags/v1")
        .expect_err("tag refspecs are not a safe automatic repair source");

    assert!(matches!(err, CrabError::Configuration { .. }));
}

#[test]
fn apply_reports_remote_repaired_items() -> TestResult {
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("source");
    std::fs::create_dir(&source)?;
    let bytes = b"original model";
    std::fs::write(source.join("model.bin"), bytes)?;
    let manifest = manifest_for("model.bin", bytes);
    let manifest_path = dir.path().join("release.json");
    write_manifest(&manifest_path, &manifest)?;
    let plan = build_plan(&manifest_path, &[source])?;
    let remote = RemoteRepairResult {
        item_repaired: vec![true],
        files: 1,
        bytes: bytes.len() as u64,
        refspecs: vec!["refs/heads/main:refs/heads/main".to_owned()],
    };

    let result = apply_plan_with_repairs(
        &plan,
        &dir.path().join("restore"),
        &[None],
        None,
        None,
        None,
        Some(&remote),
    )?;

    assert_eq!(result.remote_repaired, 1);
    assert_eq!(result.remote_bytes_repaired, bytes.len() as u64);
    assert_eq!(
        result.remote_refspecs,
        vec!["refs/heads/main:refs/heads/main"]
    );
    assert!(result.items[0].remote_repaired);
    Ok(())
}

#[test]
fn apply_restores_verified_candidate_and_is_idempotent() -> TestResult {
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("source");
    let restore = dir.path().join("restore");
    std::fs::create_dir(&source)?;
    let bytes = b"original model";
    std::fs::write(source.join("model.bin"), bytes)?;
    let manifest = manifest_for("nested/model.bin", bytes);
    let manifest_path = dir.path().join("release.json");
    write_manifest(&manifest_path, &manifest)?;
    let plan = build_plan(&manifest_path, &[source])?;

    let first = apply_plan(&plan, &restore)?;
    let second = apply_plan(&plan, &restore)?;

    assert_eq!(first.restored, 1);
    assert_eq!(first.failed, 0);
    assert_eq!(first.inventory_only, 0);
    assert_eq!(second.restored, 0);
    assert_eq!(second.already_present, 1);
    assert_eq!(second.inventory_only, 0);
    assert_eq!(std::fs::read(restore.join("nested/model.bin"))?, bytes);
    Ok(())
}

#[test]
fn apply_rejects_restore_root_that_is_file() -> TestResult {
    let dir = tempfile::tempdir()?;
    let restore = dir.path().join("restore-file");
    std::fs::write(&restore, b"not a directory")?;
    let plan = RecoverPlanPayload {
        plan_id: "plan".to_owned(),
        manifest_path: "release.json".to_owned(),
        sources: Vec::new(),
        repairable: 0,
        unrecoverable: 0,
        inventory_only: 0,
        items: Vec::new(),
    };

    let err = apply_plan(&plan, &restore).expect_err("file restore root must be rejected");

    assert!(matches!(err, CrabError::Configuration { .. }));
    Ok(())
}

#[test]
fn apply_skips_candidate_that_changes_after_plan() -> TestResult {
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("source");
    let restore = dir.path().join("restore");
    std::fs::create_dir(&source)?;
    let bytes = b"original model";
    let candidate = source.join("model.bin");
    std::fs::write(&candidate, bytes)?;
    let manifest = manifest_for("model.bin", bytes);
    let manifest_path = dir.path().join("release.json");
    write_manifest(&manifest_path, &manifest)?;
    let plan = build_plan(&manifest_path, &[source])?;
    std::fs::write(&candidate, b"changed bytes!")?;

    let result = apply_plan(&plan, &restore)?;

    assert_eq!(result.failed, 1);
    assert_eq!(result.items[0].state, RecoverApplyState::Failed);
    assert!(!restore.join("model.bin").exists());
    Ok(())
}

#[test]
fn apply_continues_after_partial_restore() -> TestResult {
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("source");
    let restore = dir.path().join("restore");
    std::fs::create_dir(&source)?;
    std::fs::create_dir(&restore)?;
    let first = b"first";
    let second = b"second";
    std::fs::write(source.join("one.bin"), first)?;
    std::fs::write(source.join("two.bin"), second)?;
    std::fs::write(restore.join("one.bin"), first)?;
    let manifest = manifest_for_many(&[
        ("one.bin", first.as_slice()),
        ("two.bin", second.as_slice()),
    ]);
    let manifest_path = dir.path().join("release.json");
    write_manifest(&manifest_path, &manifest)?;
    let plan = build_plan(&manifest_path, &[source])?;

    let result = apply_plan(&plan, &restore)?;

    assert_eq!(result.already_present, 1);
    assert_eq!(result.restored, 1);
    assert_eq!(std::fs::read(restore.join("two.bin"))?, second);
    Ok(())
}
