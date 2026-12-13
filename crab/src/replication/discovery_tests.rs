use std::sync::Arc;

use object_store::memory::InMemory;

use super::*;
use crate::replication::{ReplicationProviderKind, ReplicationRpo};

fn store_and_layout() -> (Store, StoreLayout) {
    let store = Store::new(Arc::new(InMemory::new()));
    let layout = StoreLayout::new(store.clone(), "org/repo".to_owned());
    (store, layout)
}

fn replication() -> ReplicationConfig {
    ReplicationConfig {
        primary: Some("crab://primary/org/repo".to_owned()),
        replicas: vec![ReplicaConfig {
            name: "west".to_owned(),
            provider: ReplicationProviderKind::S3,
            url: "crab://replica/replicated/org/repo".to_owned(),
            region: "us-west-2".to_owned(),
            backfill: true,
            read: true,
            rpo: ReplicationRpo::Standard,
        }],
        ..ReplicationConfig::default()
    }
}

#[tokio::test]
async fn published_discovery_round_trips_read_routing() {
    let (store, layout) = store_and_layout();
    let expected = replication();

    publish(
        &store,
        &layout,
        expected.primary.as_deref().unwrap(),
        &expected,
    )
    .await
    .unwrap();
    let loaded = load(&store, &layout, "crab://primary/org/repo/")
        .await
        .unwrap()
        .unwrap();

    assert_eq!(loaded, expected);
}

#[tokio::test]
async fn missing_discovery_keeps_primary_only_routing() {
    let (store, layout) = store_and_layout();

    let loaded = load(&store, &layout, "crab://primary/org/repo")
        .await
        .unwrap();

    assert!(loaded.is_none());
}

#[tokio::test]
async fn discovery_is_bound_to_requested_primary() {
    let (store, layout) = store_and_layout();
    let replication = replication();
    publish(
        &store,
        &layout,
        replication.primary.as_deref().unwrap(),
        &replication,
    )
    .await
    .unwrap();

    let error = load(&store, &layout, "crab://other/org/repo")
        .await
        .unwrap_err();

    assert!(matches!(error, CrabError::CorruptObject { .. }));
}

#[tokio::test]
async fn unsupported_discovery_version_fails_closed() {
    let (store, layout) = store_and_layout();
    let path = layout.replica_discovery_path();
    store
        .put_overwrite(
            &path,
            Bytes::from_static(
                br#"{"version":2,"primary":"crab://primary/org/repo","replicas":[]}"#,
            ),
        )
        .await
        .unwrap();

    let error = load(&store, &layout, "crab://primary/org/repo")
        .await
        .unwrap_err();

    assert!(matches!(error, CrabError::IncompatibleFormat { .. }));
}

#[tokio::test]
async fn discovery_populates_unconfigured_session() {
    let (store, layout) = store_and_layout();
    let mut config = Config::default();
    let expected = replication();
    let url = expected.primary.as_deref().unwrap();

    publish(&store, &layout, url, &expected).await.unwrap();
    load_if_unconfigured(&store, layout.repo_prefix(), url, &mut config)
        .await
        .unwrap();

    assert_eq!(config.replication, Some(expected));
}

#[tokio::test]
async fn explicit_local_replication_skips_discovery() {
    let (store, layout) = store_and_layout();
    let mut config = Config {
        replication: Some(ReplicationConfig::default()),
        ..Config::default()
    };

    store
        .put_overwrite(
            &layout.replica_discovery_path(),
            Bytes::from_static(b"invalid discovery"),
        )
        .await
        .unwrap();
    load_if_unconfigured(
        &store,
        layout.repo_prefix(),
        "crab://primary/org/repo",
        &mut config,
    )
    .await
    .unwrap();

    assert_eq!(config.replication, Some(ReplicationConfig::default()));
}
