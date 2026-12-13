use super::*;

#[test]
fn provider_aliases_parse() {
    assert_eq!(
        ReplicationProviderKind::parse("aws").unwrap(),
        ReplicationProviderKind::S3
    );
    assert_eq!(
        ReplicationProviderKind::parse("gs").unwrap(),
        ReplicationProviderKind::Gcs
    );
    assert_eq!(
        ReplicationProviderKind::parse("az").unwrap(),
        ReplicationProviderKind::Azure
    );
}

#[test]
fn provider_parse_error_keeps_config_origin() {
    let err = ReplicationProviderKind::parse("oracle").unwrap_err();
    assert_eq!(err.key(), "unsupported replication provider \"oracle\"");
    assert_eq!(err.origin(), "replication.provider");
}

#[test]
fn provider_maps_to_storage_provider() {
    assert_eq!(
        ReplicationProviderKind::S3.storage_provider_kind(),
        StorageProviderKind::S3
    );
    assert_eq!(
        ReplicationProviderKind::Gcs.storage_provider_kind(),
        StorageProviderKind::Gcs
    );
    assert_eq!(
        ReplicationProviderKind::Azure.storage_provider_kind(),
        StorageProviderKind::Azure
    );
}

#[test]
fn storage_provider_maps_to_replication_provider() {
    assert_eq!(
        ReplicationProviderKind::from_storage_provider_kind(StorageProviderKind::S3),
        Some(ReplicationProviderKind::S3)
    );
    assert_eq!(
        ReplicationProviderKind::from_storage_provider_kind(StorageProviderKind::Gcs),
        Some(ReplicationProviderKind::Gcs)
    );
    assert_eq!(
        ReplicationProviderKind::from_storage_provider_kind(StorageProviderKind::Azure),
        Some(ReplicationProviderKind::Azure)
    );
    assert_eq!(
        ReplicationProviderKind::from_storage_provider_kind(StorageProviderKind::Local),
        None
    );
}

#[test]
fn rpo_aliases_parse() {
    assert_eq!(
        ReplicationRpo::parse("standard").unwrap(),
        ReplicationRpo::Standard
    );
    assert_eq!(ReplicationRpo::parse("fast").unwrap(), ReplicationRpo::Fast);
}

#[test]
fn config_helpers_report_enabled_modes() {
    let mut config = ReplicationConfig::default();
    assert!(!config.has_read_replicas());
    assert!(!config.is_active_active());

    config.mode = ReplicationMode::ActiveActive;
    config.replicas.push(ReplicaConfig {
        name: "west".into(),
        provider: ReplicationProviderKind::S3,
        url: "s3://bucket/repo".into(),
        region: "us-west-2".into(),
        backfill: false,
        read: true,
        rpo: ReplicationRpo::Standard,
    });

    assert!(config.has_read_replicas());
    assert!(config.is_active_active());
}
