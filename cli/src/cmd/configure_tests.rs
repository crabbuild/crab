use super::*;

#[test]
fn provider_prompt_accepts_numbers_names_and_default() {
    assert_eq!(parse_provider_choice(""), Some(StorageProvider::S3));
    assert_eq!(parse_provider_choice("2"), Some(StorageProvider::Gcs));
    assert_eq!(parse_provider_choice("AZURE"), Some(StorageProvider::Azure));
    assert_eq!(parse_provider_choice("local"), None);
}

#[test]
fn storage_path_uses_provider_specific_scheme() {
    assert_eq!(
        remote_from_input(&StorageProvider::S3, "team/models").as_deref(),
        Some("s3://team/models")
    );
    assert_eq!(
        remote_from_input(&StorageProvider::Gcs, "team/models").as_deref(),
        Some("gs://team/models")
    );
    assert_eq!(
        remote_from_input(&StorageProvider::Azure, "team/models").as_deref(),
        Some("azure://team/models")
    );
}

#[test]
fn storage_path_accepts_full_remote_and_rejects_bucket_only() {
    assert_eq!(
        remote_from_input(&StorageProvider::S3, "gs://team/models").as_deref(),
        Some("gs://team/models")
    );
    assert_eq!(remote_from_input(&StorageProvider::S3, "team"), None);
}

#[test]
fn explicit_plan_rejects_invalid_remote() {
    let result = configure_plan(
        "team/models".to_owned(),
        Some(StorageProvider::S3),
        None,
        None,
    );
    assert!(matches!(result, Err(CrabError::Configuration { .. })));
}

#[tokio::test]
async fn dry_run_does_not_create_repository_state() {
    let root = tempfile::tempdir().unwrap();
    let args = ConfigureArgs {
        remote: Some("s3://team-data/models".to_owned()),
        storage_provider: Some(StorageProvider::S3),
        gc_list_profile: None,
        aws_profile: Some("ml-team".to_owned()),
        track: vec!["*.safetensors".to_owned()],
        no_auto_track: false,
        dry_run: true,
    };

    run_configure_at(root.path(), args, &CancellationToken::new())
        .await
        .unwrap();

    assert!(!root.path().join(".git").exists());
    assert!(!root.path().join(".crab").exists());
    assert!(!root.path().join("crab.toml").exists());
    assert!(!root.path().join(".gitattributes").exists());
}
