use super::*;

use crab_types::pointer::Pointer;

fn sample_hash() -> [u8; 32] {
    let mut h = [0u8; 32];
    for (i, byte) in h.iter_mut().enumerate() {
        *byte = i as u8;
    }
    h
}

fn sample_pointer(size: u64) -> Pointer {
    Pointer {
        file_hash: sample_hash(),
        size,
        shard_hint: None,
    }
}

#[test]
fn matches_pattern_star_ext() {
    assert!(matches_pattern("*.bin", "model.bin"));
    assert!(matches_pattern("*.bin", "sub/model.bin"));
    assert!(!matches_pattern("*.bin", "model.txt"));
}

#[test]
fn matches_pattern_wildcard_all() {
    assert!(matches_pattern("*", "anything.txt"));
    assert!(matches_pattern("**", "deep/nested/file.rs"));
    assert!(matches_pattern("**/*", "deep/nested/file.rs"));
}

#[test]
fn matches_pattern_exact() {
    assert!(matches_pattern("data.bin", "data.bin"));
    assert!(!matches_pattern("data.bin", "other.bin"));
}

#[test]
fn matches_pattern_dir_prefix() {
    assert!(matches_pattern("models/**", "models/weights.bin"));
    assert!(matches_pattern("models/**", "models/sub/weights.bin"));
    assert!(!matches_pattern("models/**", "other/weights.bin"));
    assert!(!matches_pattern("models/**", "models-old/weights.bin"));
}

#[test]
fn check_tracking_finds_matching_rule() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(".gitattributes"),
        "*.bin filter=crab diff=crab merge=crab -text\n*.safetensors filter=crab -text\n",
    )
    .unwrap();

    let (tracked, rule) = check_tracking(dir.path(), Path::new("model.bin"));
    assert!(tracked);
    assert_eq!(
        rule.as_deref(),
        Some("*.bin filter=crab diff=crab merge=crab -text")
    );
}

#[test]
fn check_tracking_returns_false_for_untracked() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(".gitattributes"),
        "*.bin filter=crab diff=crab merge=crab -text\n",
    )
    .unwrap();

    let (tracked, rule) = check_tracking(dir.path(), Path::new("readme.txt"));
    assert!(!tracked);
    assert!(rule.is_none());
}

#[test]
fn check_tracking_returns_false_when_no_gitattributes() {
    let dir = tempfile::tempdir().unwrap();
    let (tracked, rule) = check_tracking(dir.path(), Path::new("model.bin"));
    assert!(!tracked);
    assert!(rule.is_none());
}

#[test]
fn check_tracking_ignores_comments() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(".gitattributes"),
        "# *.bin filter=crab\n*.safetensors filter=crab -text\n",
    )
    .unwrap();

    let (tracked, _) = check_tracking(dir.path(), Path::new("model.bin"));
    assert!(!tracked);

    let (tracked, _) = check_tracking(dir.path(), Path::new("weights.safetensors"));
    assert!(tracked);
}

#[test]
fn analyze_pointer_file() {
    let dir = tempfile::tempdir().unwrap();
    let ptr = sample_pointer(4096);
    let path = dir.path().join("model.bin");
    std::fs::write(&path, ptr.serialize()).unwrap();

    let analysis = analyze_file(dir.path(), Path::new("model.bin")).unwrap();

    assert_eq!(analysis.hydration_state, Some("pointer"));
    assert!(analysis.pointer_metadata.is_some());
    let info = analysis.pointer_metadata.unwrap();
    assert_eq!(info.original_size, 4096);
    assert_eq!(info.file_hash.len(), 64);
    assert!(analysis.on_disk_size.is_some());
}

#[test]
fn analyze_hydrated_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data.bin");
    std::fs::write(&path, vec![0xAB; 8192]).unwrap();

    let analysis = analyze_file(dir.path(), Path::new("data.bin")).unwrap();

    assert_eq!(analysis.hydration_state, Some("hydrated"));
    assert!(analysis.pointer_metadata.is_none());
    assert_eq!(analysis.on_disk_size, Some(8192));
}

#[test]
fn run_why_file_not_found() {
    let err = run_why("/nonexistent/path/file.bin", OutputMode::Text);
    assert!(err.is_err());
}

#[test]
fn why_result_json_serialization() {
    let result = WhyResult {
        path: "model.bin".to_owned(),
        tracked: true,
        tracking_rule: Some("*.bin filter=crab -text".to_owned()),
        hydration_state: Some("pointer".to_owned()),
        pointer_metadata: Some(PointerInfo {
            file_hash: "a".repeat(64),
            original_size: 1024,
            shard_hint: None,
        }),
        on_disk_size: Some(128),
        size_matches_pointer: None,
    };

    let json = serde_json::to_string(&result).unwrap();
    assert!(json.contains("\"tracked\":true"));
    assert!(json.contains("\"hydration_state\":\"pointer\""));
    assert!(json.contains("\"original_size\":1024"));
}
