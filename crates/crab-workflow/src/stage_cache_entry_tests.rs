use super::*;

fn cached_out(path: &str, push: bool) -> CachedOut {
    CachedOut {
        path: PathBuf::from(path),
        kind: OutKind::File,
        push,
        remote: None,
        file_hash: format!("b3:{}", "ab".repeat(32)),
        size: 1,
        mode: 0o644,
        tree_manifest: None,
    }
}

fn entry_with_outs(outs: Vec<CachedOut>) -> StageCacheEntry {
    StageCacheEntry {
        schema_version: ENTRY_SCHEMA_VERSION,
        stage_hash: StageHash([0xab; 32]),
        stage_name: "train".to_owned(),
        cmd: CachedCmd::Shell {
            shell: "python train.py".to_owned(),
        },
        outs,
        metrics: vec![cached_out("metrics.json", true)],
        plots: vec![cached_out("plots/curve.json", true)],
        executed_at: "2026-01-01T00:00:00.000Z".to_owned(),
        duration_ms: 12,
        exec_id: None,
        attempts: 1,
        host_fingerprint: "host".to_owned(),
    }
}

#[test]
fn remote_push_enabled_requires_all_outs_pushable() {
    assert!(entry_with_outs(vec![cached_out("model.bin", true)]).remote_push_enabled());
    assert!(!entry_with_outs(vec![cached_out("model.bin", false)]).remote_push_enabled());
}

#[test]
fn cached_artifacts_preserves_output_metric_plot_order() {
    let entry = entry_with_outs(vec![cached_out("model.bin", true)]);
    let paths: Vec<_> = cached_artifacts(&entry)
        .map(|out| out.path.to_string_lossy().into_owned())
        .collect();
    assert_eq!(paths, ["model.bin", "metrics.json", "plots/curve.json"]);
}

#[test]
fn cache_entry_validation_accepts_identical_policy_and_metric_records() {
    let entry = entry_with_outs(vec![cached_out("metrics.json", true)]);
    validate_stage_cache_entry(&entry).unwrap();

    let paths: Vec<_> = cached_artifacts(&entry)
        .map(|out| out.path.to_string_lossy().into_owned())
        .collect();
    assert_eq!(paths, ["metrics.json", "plots/curve.json"]);
}

#[test]
fn cache_entry_validation_rejects_conflicting_duplicate_records() {
    let entry = entry_with_outs(vec![cached_out("metrics.json", false)]);
    let error = validate_stage_cache_entry(&entry).unwrap_err();
    assert!(matches!(error, WorkflowError::CacheEntryInvalid { .. }));
    assert!(error.to_string().contains("conflicting"));
}

#[test]
fn cached_out_serde_defaults_push_to_true() {
    let json = format!(
        r#"{{
                "path":"model.bin",
                "kind":"File",
                "file_hash":"b3:{}",
                "size":1,
                "mode":420
            }}"#,
        "ab".repeat(32)
    );
    let out: CachedOut = serde_json::from_str(&json).unwrap();
    assert!(out.push);
    assert!(out.tree_manifest.is_none());
}

#[test]
fn cache_entry_validation_accepts_executor_shape() {
    validate_stage_cache_entry(&entry_with_outs(vec![cached_out("model.bin", true)])).unwrap();
}

#[test]
fn cache_entry_validation_rejects_unsafe_output_path() {
    let mut entry = entry_with_outs(vec![cached_out("../escape", true)]);
    let error = validate_stage_cache_entry(&entry).unwrap_err();
    assert!(matches!(error, WorkflowError::CacheEntryInvalid { .. }));

    entry.outs[0].path = PathBuf::from("model.bin");
    entry.outs[0].file_hash = "b3:short".to_owned();
    let error = validate_stage_cache_entry(&entry).unwrap_err();
    assert!(matches!(error, WorkflowError::CacheEntryInvalid { .. }));
}

#[test]
fn cache_entry_validation_rejects_oversized_artifacts() {
    let mut entry = entry_with_outs(vec![cached_out("model.bin", true)]);
    entry.outs[0].size = MAX_STAGE_CACHE_ARTIFACT_BYTES + 1;
    let error = validate_stage_cache_entry(&entry).unwrap_err();
    assert!(matches!(error, WorkflowError::CacheEntryInvalid { .. }));
}

#[test]
fn tree_manifest_validation_rejects_duplicate_and_nested_file_paths() {
    let duplicate = vec![
        TreeManifestEntry {
            path: "weights.bin".to_owned(),
            kind: "file".to_owned(),
            hash: format!("b3:{}", "ab".repeat(32)),
            size: 1,
            mode: 0o644,
        },
        TreeManifestEntry {
            path: "weights.bin".to_owned(),
            kind: "file".to_owned(),
            hash: format!("b3:{}", "cd".repeat(32)),
            size: 1,
            mode: 0o644,
        },
    ];
    assert!(validate_tree_manifest(&duplicate).is_err());

    let nested_file = vec![
        TreeManifestEntry {
            path: "weights".to_owned(),
            kind: "file".to_owned(),
            hash: format!("b3:{}", "ab".repeat(32)),
            size: 1,
            mode: 0o644,
        },
        TreeManifestEntry {
            path: "weights/member.bin".to_owned(),
            kind: "file".to_owned(),
            hash: format!("b3:{}", "cd".repeat(32)),
            size: 1,
            mode: 0o644,
        },
    ];
    assert!(validate_tree_manifest(&nested_file).is_err());
}
