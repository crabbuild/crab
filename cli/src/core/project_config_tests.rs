use super::*;
use crab_types::replication::{ReplicaConfig, ReplicationProviderKind, ReplicationRpo};
use std::fs;
use tempfile::TempDir;

#[test]
fn round_trip_full_config() {
    let config = ProjectConfig {
        version: CONFIG_VERSION,
        remote: RemoteConfig {
            url: "crab://my-bucket/my-repo".to_string(),
        },
        track: Some(TrackConfig {
            patterns: vec!["*.bin".to_string(), "*.safetensors".to_string()],
        }),
        hydrate: Some(HydrateConfig {
            default: HydrateMode::Lazy,
            auto_patterns: Some(vec!["*.py".to_string(), "*.rs".to_string()]),
        }),
        mirror: Some(MirrorConfig {
            origin_remote: "origin".to_string(),
            crab_remote: "crab".to_string(),
        }),
        replication: Some(ReplicationConfig {
            primary: Some("crab://my-bucket/my-repo".to_string()),
            replicas: vec![ReplicaConfig {
                name: "west".to_string(),
                provider: ReplicationProviderKind::S3,
                url: "s3://my-bucket-west/my-repo".to_string(),
                region: "us-west-2".to_string(),
                backfill: false,
                read: true,
                rpo: ReplicationRpo::Fast,
            }],
            ..ReplicationConfig::default()
        }),
        auth: Some(ProjectAuthConfig {
            storage_provider: Some(crate::core::config::StorageProvider::S3),
        }),
        prefetch: None,
        workflow: None,
    };

    let dir = TempDir::new().unwrap();
    let path = dir.path().join("crab.toml");

    ProjectConfig::write(&path, &config).unwrap();

    let content = fs::read_to_string(&path).unwrap();
    assert!(content.starts_with("# Crab project configuration"));

    let loaded = ProjectConfig::load(&path).unwrap();
    assert_eq!(loaded.remote.url, "crab://my-bucket/my-repo");
    assert_eq!(
        loaded.track.as_ref().unwrap().patterns,
        vec!["*.bin", "*.safetensors"]
    );
    assert!(matches!(
        loaded.hydrate.as_ref().unwrap().default,
        HydrateMode::Lazy
    ));
    assert_eq!(loaded.mirror.as_ref().unwrap().origin_remote, "origin");
    assert_eq!(
        loaded.replication.as_ref().unwrap().replicas[0].provider,
        ReplicationProviderKind::S3
    );
    assert_eq!(
        loaded.auth.as_ref().unwrap().storage_provider,
        Some(crate::core::config::StorageProvider::S3)
    );
}

#[test]
fn partial_config_only_remote() {
    let toml_content = r#"
[remote]
url = "crab://bucket/repo"
"#;
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("crab.toml");
    fs::write(&path, toml_content).unwrap();

    let config = ProjectConfig::load(&path).unwrap();
    assert_eq!(config.remote.url, "crab://bucket/repo");
    assert!(config.track.is_none());
    assert!(config.hydrate.is_none());
    assert!(config.mirror.is_none());
    assert!(config.auth.is_none());
}

#[test]
fn discover_walks_up_directories() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    // Write config at root
    let config = ProjectConfig {
        version: CONFIG_VERSION,
        remote: RemoteConfig {
            url: "crab://found/it".to_string(),
        },
        track: None,
        hydrate: None,
        mirror: None,
        replication: None,
        auth: None,
        prefetch: None,
        workflow: None,
    };
    ProjectConfig::write(&root.join("crab.toml"), &config).unwrap();

    // Create nested directory
    let nested = root.join("a").join("b").join("c");
    fs::create_dir_all(&nested).unwrap();

    // Discover from nested should find root config
    let found = ProjectConfig::load_for_repo(&nested).unwrap().unwrap();
    assert_eq!(found.remote.url, "crab://found/it");
}

#[test]
fn discover_returns_none_when_missing() {
    let dir = TempDir::new().unwrap();
    let nested = dir.path().join("no").join("config").join("here");
    fs::create_dir_all(&nested).unwrap();

    assert!(ProjectConfig::load_for_repo(&nested).unwrap().is_none());
}

#[test]
fn retired_hidden_config_is_ignored() {
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join(".crab.toml"),
        "[remote]\nurl = \"crab://retired/repo\"\n",
    )
    .unwrap();

    assert!(ProjectConfig::load_for_repo(dir.path()).unwrap().is_none());
}

#[test]
fn project_config_rejects_local_aws_profile() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join(CONFIG_FILE_NAME);
    fs::write(
        &path,
        "[remote]\nurl = \"crab://bucket/repo\"\n\n[auth]\nprofile = \"local-only\"\n",
    )
    .unwrap();

    assert!(ProjectConfig::load(&path).is_err());
}

#[test]
fn hydrate_mode_eager_round_trip() {
    let toml_content = r#"
[remote]
url = "crab://bucket/repo"

[hydrate]
default = "eager"
"#;
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("crab.toml");
    fs::write(&path, toml_content).unwrap();

    let config = ProjectConfig::load(&path).unwrap();
    assert!(matches!(
        config.hydrate.as_ref().unwrap().default,
        HydrateMode::Eager
    ));
}
