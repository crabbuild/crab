use super::*;
use tempfile::TempDir;

#[test]
fn refs_encode_names_and_normalize_stages() {
    let version = format!("b3:{}", "ab".repeat(32));
    assert_eq!(
        artifact_version_ref("model/v1", &version).unwrap(),
        format!(
            "{ARTIFACT_REF_PREFIX}/model%2Fv1/versions/{}",
            "ab".repeat(32)
        )
    );
    assert_eq!(
        artifact_stage_ref("model", "Production")
            .unwrap_err()
            .to_string(),
        "DVC migration input invalid in Production: artifact_stage_invalid"
    );
}

#[test]
fn registry_promotion_is_compare_and_swap() {
    let mut registry = ArtifactRegistry::default();
    let mut manifest = ArtifactManifest {
        schema_version: ARTIFACT_SCHEMA_VERSION,
        name: "model".to_owned(),
        version_id: String::new(),
        path: "model.bin".to_owned(),
        kind: "model".to_owned(),
        content_hash: format!("b3:{}", "cd".repeat(32)),
        size: 3,
        source_commit: None,
        created_at_unix_ms: 0,
        annotations: BTreeMap::new(),
    };
    manifest.version_id = manifest_identity(&manifest).unwrap();
    registry.insert_version(manifest.clone()).unwrap();
    let version = manifest.version_id;
    registry
        .promote("model", &version, "production", None)
        .unwrap();
    assert!(
        registry
            .promote("model", &version, "production", Some("b3:00"))
            .is_err()
    );
}

#[test]
fn manifest_snapshot_is_immutable_local_copy() {
    let temp = TempDir::new().unwrap();
    let source = temp.path().join("source");
    let destination = temp.path().join("snapshot/file");
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("file"), b"one").unwrap();
    snapshot_payload(&source, &destination).unwrap();
    fs::write(source.join("file"), b"two").unwrap();
    assert_eq!(fs::read(destination.join("file")).unwrap(), b"one");
}

#[test]
fn payload_verification_rejects_corruption() {
    let temp = TempDir::new().unwrap();
    let source = temp.path().join("source.bin");
    fs::write(&source, b"immutable").unwrap();
    let (expected_hash, expected_size) = hash_file(&source).unwrap();
    verify_payload(&source, &expected_hash, expected_size).unwrap();
    fs::write(&source, b"corrupted").unwrap();
    assert!(verify_payload(&source, &expected_hash, expected_size).is_err());
}

#[tokio::test]
async fn remote_artifact_round_trip_publishes_stage_and_history() {
    let temp = TempDir::new().unwrap();
    let source = temp.path().join("model.bin");
    fs::write(&source, b"remote-model").unwrap();
    let declaration = ArtifactDecl {
        name: "model".to_owned(),
        path: "model.bin".to_owned(),
        kind: "model".to_owned(),
        description: None,
        labels: Vec::new(),
        metadata: BTreeMap::new(),
    };
    let (manifest, source_path) = manifest_from_path(temp.path(), &declaration, None).unwrap();
    let store = WorkflowStore::new(std::sync::Arc::new(object_store::memory::InMemory::new()));
    publish_remote_artifact(&store, "repo", &manifest, &source_path)
        .await
        .unwrap();
    let version_ref = ObjectPath::from(format!(
        "repo/{}",
        artifact_version_ref("model", &manifest.version_id).unwrap()
    ));
    assert!(store.get_with_etag(&version_ref).await.is_ok());
    assert!(
        store
            .get_with_etag(&ObjectPath::from(
                artifact_version_ref("model", &manifest.version_id).unwrap()
            ))
            .await
            .is_err()
    );
    let reachable = reachable_remote_artifact_objects(&store, "repo")
        .await
        .unwrap();
    assert!(reachable.contains(version_ref.as_ref()));
    let event = promote_remote_artifact(
        &store,
        "repo",
        "model",
        &manifest.version_id,
        "production",
        None,
    )
    .await
    .unwrap();
    assert_eq!(event.version_id, manifest.version_id);

    let registry = read_remote_artifact_registry(&store, "repo").await.unwrap();
    assert_eq!(
        registry
            .stages
            .get("model")
            .and_then(|stages| stages.get("production")),
        Some(&manifest.version_id)
    );
    assert_eq!(registry.history.len(), 1);

    let envelope = read_remote_artifact(&store, "repo", "model", None, Some("production"))
        .await
        .unwrap();
    let destination = temp.path().join("downloaded.bin");
    download_remote_artifact(&store, "repo", &envelope, &destination)
        .await
        .unwrap();
    assert_eq!(fs::read(destination).unwrap(), b"remote-model");

    fs::write(&source, b"remote-model-v2").unwrap();
    let (next_manifest, next_source_path) =
        manifest_from_path(temp.path(), &declaration, None).unwrap();
    publish_remote_artifact(&store, "repo", &next_manifest, &next_source_path)
        .await
        .unwrap();
    let next_event = promote_remote_artifact(
        &store,
        "repo",
        "model",
        &next_manifest.version_id,
        "production",
        Some(&manifest.version_id),
    )
    .await
    .unwrap();
    assert_eq!(next_event.previous_version_id, Some(manifest.version_id));
    let registry = read_remote_artifact_registry(&store, "repo").await.unwrap();
    assert_eq!(registry.history.len(), 2);
}

#[tokio::test]
async fn remote_artifact_reachability_fails_when_payload_is_missing() {
    let temp = TempDir::new().unwrap();
    let source = temp.path().join("model.bin");
    fs::write(&source, b"remote-model").unwrap();
    let declaration = ArtifactDecl {
        name: "model".to_owned(),
        path: "model.bin".to_owned(),
        kind: "model".to_owned(),
        description: None,
        labels: Vec::new(),
        metadata: BTreeMap::new(),
    };
    let (manifest, source_path) = manifest_from_path(temp.path(), &declaration, None).unwrap();
    let store = WorkflowStore::new(std::sync::Arc::new(object_store::memory::InMemory::new()));
    publish_remote_artifact(&store, "repo", &manifest, &source_path)
        .await
        .unwrap();

    let payload_root = remote_artifact_payload_root("repo", &manifest.content_hash).unwrap();
    store
        .delete(&remote_artifact_file_path(&payload_root))
        .await
        .unwrap();

    let error = reachable_remote_artifact_objects(&store, "repo")
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        WorkflowError::DvcMigrationInvalid { key, .. }
            if key == "artifact_remote_payload_missing"
    ));
}

#[tokio::test]
async fn pending_remote_promotion_is_visible_and_recoverable() {
    let temp = TempDir::new().unwrap();
    let source = temp.path().join("model.bin");
    fs::write(&source, b"pending-model").unwrap();
    let declaration = ArtifactDecl {
        name: "model".to_owned(),
        path: "model.bin".to_owned(),
        kind: "model".to_owned(),
        description: None,
        labels: Vec::new(),
        metadata: BTreeMap::new(),
    };
    let (manifest, source_path) = manifest_from_path(temp.path(), &declaration, None).unwrap();
    let store = WorkflowStore::new(std::sync::Arc::new(object_store::memory::InMemory::new()));
    publish_remote_artifact(&store, "repo", &manifest, &source_path)
        .await
        .unwrap();

    let event = ArtifactPromotion {
        name: "model".to_owned(),
        stage: "production".to_owned(),
        version_id: manifest.version_id.clone(),
        previous_version_id: None,
        created_at_unix_ms: now_unix_ms(),
    };
    let promotion_id = Uuid::now_v7().to_string();
    let pending_path = ObjectPath::from(remote_pending_path("repo", &promotion_id).unwrap());
    store
        .create_strict(
            &pending_path,
            Bytes::from(serde_json::to_vec(&event).unwrap()),
        )
        .await
        .unwrap();
    let stage_path = ObjectPath::from(remote_stage_path("repo", "model", "production").unwrap());
    store
        .create_strict(
            &stage_path,
            Bytes::from(manifest.version_id.as_bytes().to_vec()),
        )
        .await
        .unwrap();

    let registry = read_remote_artifact_registry(&store, "repo").await.unwrap();
    assert_eq!(registry.history, vec![event.clone()]);
    let reachable = reachable_remote_artifact_objects(&store, "repo")
        .await
        .unwrap();
    assert!(reachable.contains(pending_path.as_ref()));

    let finalized = finalize_pending_promotions(&store, "repo").await.unwrap();
    assert_eq!(finalized, vec![event]);
    assert!(store.get_with_etag(&pending_path).await.is_err());
    let history_prefix = ObjectPath::from("repo/workflow/artifacts/history");
    assert_eq!(store.list_prefix(&history_prefix).await.unwrap().len(), 1);
}

#[tokio::test]
async fn remote_directory_artifact_round_trip_preserves_tree_and_modes() {
    let temp = TempDir::new().unwrap();
    let source = temp.path().join("model");
    fs::create_dir_all(source.join("nested/empty")).unwrap();
    fs::write(source.join("nested/weights.bin"), b"weights").unwrap();
    let declaration = ArtifactDecl {
        name: "model".to_owned(),
        path: "model".to_owned(),
        kind: "model".to_owned(),
        description: None,
        labels: Vec::new(),
        metadata: BTreeMap::new(),
    };
    let (manifest, source_path) = manifest_from_path(temp.path(), &declaration, None).unwrap();
    let store = WorkflowStore::new(std::sync::Arc::new(object_store::memory::InMemory::new()));
    publish_remote_artifact(&store, "repo", &manifest, &source_path)
        .await
        .unwrap();
    promote_remote_artifact(
        &store,
        "repo",
        "model",
        &manifest.version_id,
        "production",
        None,
    )
    .await
    .unwrap();

    let envelope = read_remote_artifact(&store, "repo", "model", None, Some("production"))
        .await
        .unwrap();
    assert_eq!(envelope.payload_kind, RemoteArtifactPayloadKind::Directory);
    let destination = temp.path().join("downloaded-model");
    download_remote_artifact(&store, "repo", &envelope, &destination)
        .await
        .unwrap();
    verify_payload(&destination, &manifest.content_hash, manifest.size).unwrap();
    assert_eq!(
        fs::read(destination.join("nested/weights.bin")).unwrap(),
        b"weights"
    );
    assert!(destination.join("nested/empty").is_dir());
}

#[test]
fn dvc_artifact_aliases_are_retained_by_the_catalog() {
    let value: Value = serde_yaml::from_str(
        r#"
path: models/resnet.pt
type: model
desc: CV classification
meta:
  framework: pytorch
"#,
    )
    .unwrap();
    let declaration = ArtifactDecl::from_value("cv-classification", &value).unwrap();
    assert_eq!(
        declaration.description.as_deref(),
        Some("CV classification")
    );
    assert_eq!(
        declaration.metadata.get("framework").map(String::as_str),
        Some("pytorch")
    );
}

#[test]
fn artifact_catalog_rejects_unrepresented_fields() {
    let value: Value = serde_yaml::from_str(
        r#"
path: models/resnet.pt
remote: models
"#,
    )
    .unwrap();
    assert!(ArtifactDecl::from_value("model", &value).is_err());
}

#[cfg(unix)]
#[test]
fn snapshot_rejects_symlinked_parent_directories() {
    use std::os::unix::fs::symlink;

    let temp = TempDir::new().unwrap();
    let source = temp.path().join("source.bin");
    fs::write(&source, b"payload").unwrap();
    let outside = temp.path().join("outside");
    fs::create_dir(&outside).unwrap();
    symlink(&outside, temp.path().join("owned")).unwrap();
    let destination = temp.path().join("owned/payload");
    assert!(snapshot_payload(&source, &destination).is_err());
    assert!(!outside.join("payload").exists());
}
