use super::*;

type TestResult = std::result::Result<(), Box<dyn std::error::Error>>;

fn sample_manifest() -> ReleaseManifest {
    ReleaseManifest {
        schema_version: RELEASE_MANIFEST_SCHEMA_VERSION,
        release_id: "model-v1".to_owned(),
        revision: ReleaseRevision {
            requested: "v1".to_owned(),
            commit: "0123456789012345678901234567890123456789".to_owned(),
        },
        selected_refs: BTreeMap::from([(
            "refs/tags/v1".to_owned(),
            ReleaseRefTarget {
                oid: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned(),
                peeled_oid: Some("0123456789012345678901234567890123456789".to_owned()),
            },
        )]),
        crab: ReleaseCrabInventory {
            large_files: vec![
                ReleaseLargeFile {
                    path: "z.bin".to_owned(),
                    file_hash: "b3:2222".to_owned(),
                    size: 2,
                    shard_hint: None,
                },
                ReleaseLargeFile {
                    path: "a.bin".to_owned(),
                    file_hash: "b3:1111".to_owned(),
                    size: 1,
                    shard_hint: Some("b3:aaaa".to_owned()),
                },
            ],
        },
        workflow: ReleaseWorkflowMetadata {
            params: BTreeMap::from([("model.lr".to_owned(), "0.01".to_owned())]),
            metrics: BTreeMap::from([("accuracy".to_owned(), "0.95".to_owned())]),
            stages: vec![
                ReleaseWorkflowStage {
                    name: "train".to_owned(),
                    stage_hash: "b3:bbbb".to_owned(),
                    outs: vec![ReleaseWorkflowOutput {
                        path: "model.bin".to_owned(),
                        file_hash: "b3:3333".to_owned(),
                        size: 3,
                    }],
                },
                ReleaseWorkflowStage {
                    name: "prep".to_owned(),
                    stage_hash: "b3:aaaa".to_owned(),
                    outs: vec![ReleaseWorkflowOutput {
                        path: "features.bin".to_owned(),
                        file_hash: "b3:4444".to_owned(),
                        size: 4,
                    }],
                },
            ],
        },
        signature: ReleaseSignature::default(),
    }
}

#[test]
fn canonical_bytes_sort_lists() -> TestResult {
    let left = sample_manifest();
    let mut right = sample_manifest();
    right.crab.large_files.reverse();
    right.workflow.stages.reverse();

    assert_eq!(left.canonical_bytes()?, right.canonical_bytes()?);
    assert_eq!(left.content_digest()?, right.content_digest()?);
    Ok(())
}

#[test]
fn digest_changes_on_content_change() -> TestResult {
    let left = sample_manifest();
    let mut right = sample_manifest();
    right.crab.large_files[0].file_hash = "b3:changed".to_owned();

    assert_ne!(left.content_digest()?, right.content_digest()?);
    Ok(())
}

#[test]
fn identity_digest_ignores_detached_signature_metadata() -> TestResult {
    let left = sample_manifest();
    let mut right = sample_manifest();
    right.signature = ReleaseSignature {
        state: ReleaseSignatureState::Signed,
        key_id: Some("key-1".to_owned()),
        signature_digest: Some("b3:abc".to_owned()),
    };

    assert_ne!(left.content_digest()?, right.content_digest()?);
    assert_eq!(left.identity_digest()?, right.identity_digest()?);
    Ok(())
}

#[test]
fn canonical_bytes_are_compact_json() -> TestResult {
    let bytes = sample_manifest().canonical_bytes()?;
    let text = String::from_utf8(bytes)?;

    assert!(text.starts_with("{\"schema_version\":1,"));
    assert!(text.contains("\"large_files\":[{\"path\":\"a.bin\""));
    assert!(!text.contains('\n'));
    Ok(())
}
