use std::sync::Arc;

use bytes::Bytes;
use crab_metadata::capsule_protocol::{
    PointerCatalog, RepositoryRoot, RootRecord, ShardCatalogEntry, XorbCatalogEntry,
    XorbChunkEntry, create_root,
};
use crab_xet::{
    shard::{MDBXorbInfo, ShardWriter, XorbChunkSequenceEntry, XorbChunkSequenceHeader},
    xorb::{
        builder::{RunId, XorbBuilder},
        format::Chunk,
    },
};
use object_store::memory::InMemory;

use super::*;

#[test]
fn read_policy_parses_operator_values() {
    assert_eq!(
        ReadRoutingPolicy::parse("prefer-local").unwrap(),
        ReadRoutingPolicy::PreferLocal
    );
    assert_eq!(
        ReadRoutingPolicy::parse("primary").unwrap(),
        ReadRoutingPolicy::PreferPrimary
    );
    assert_eq!(
        ReadRoutingPolicy::parse("disabled").unwrap(),
        ReadRoutingPolicy::ReadDisabled
    );
    assert_eq!(
        ReadRoutingPolicy::parse("replica:west").unwrap(),
        ReadRoutingPolicy::ReplicaName("west".into())
    );
}

#[test]
fn read_policy_rejects_empty_replica_name() {
    let error = ReadRoutingPolicy::parse("replica:").unwrap_err();

    assert!(error.to_string().contains("requires a replica name"));
}

fn replica_config(name: &str, read: bool) -> ReplicaConfig {
    ReplicaConfig {
        name: name.to_owned(),
        provider: crab_types::replication::ReplicationProviderKind::S3,
        url: format!("s3://bucket/{name}"),
        region: "us-west-2".to_owned(),
        backfill: false,
        read,
        rpo: crab_types::replication::ReplicationRpo::Standard,
    }
}

#[test]
fn replica_config_candidate_derives_name_and_read_flag() {
    let west = replica_config("west", true);
    let disabled = replica_config("disabled", false);

    let selected = select_read_replicas(
        [
            ReadReplicaCandidate::from_replica_config(west),
            ReadReplicaCandidate::from_replica_config(disabled),
        ],
        &ReadRoutingPolicy::PreferLocal,
    )
    .unwrap();

    assert_eq!(selected.len(), 1);
    assert_eq!(selected[0].name, "west");
}

#[test]
fn borrowed_replica_config_candidate_preserves_target_reference() {
    let west = replica_config("west", true);
    let east = replica_config("east", true);

    let selected = select_read_replicas(
        [
            ReadReplicaCandidate::from_replica_config_ref(&east),
            ReadReplicaCandidate::from_replica_config_ref(&west),
        ],
        &ReadRoutingPolicy::ReplicaName("west".to_owned()),
    )
    .unwrap();

    assert_eq!(selected, vec![&west]);
}

#[test]
fn read_policy_keeps_enabled_replicas_in_order() {
    let selected = select_read_replicas(
        [
            ReadReplicaCandidate::new("east", true, "east-target"),
            ReadReplicaCandidate::new("disabled", false, "disabled-target"),
            ReadReplicaCandidate::new("west", true, "west-target"),
        ],
        &ReadRoutingPolicy::PreferLocal,
    )
    .unwrap();

    assert_eq!(selected, ["east-target", "west-target"]);
}

#[test]
fn read_policy_can_force_named_replica() {
    let selected = select_read_replicas(
        [
            ReadReplicaCandidate::new("east", true, "east-target"),
            ReadReplicaCandidate::new("west", true, "west-target"),
        ],
        &ReadRoutingPolicy::ReplicaName("west".into()),
    )
    .unwrap();

    assert_eq!(selected, ["west-target"]);
}

#[test]
fn read_policy_rejects_disabled_named_replica() {
    let error = select_read_replicas(
        [
            ReadReplicaCandidate::new("east", true, "east-target"),
            ReadReplicaCandidate::new("west", false, "west-target"),
        ],
        &ReadRoutingPolicy::ReplicaName("west".into()),
    )
    .unwrap_err();

    assert!(error.to_string().contains("disabled for read routing"));
}

#[test]
fn primary_policies_skip_replicas() {
    for policy in [
        ReadRoutingPolicy::PreferPrimary,
        ReadRoutingPolicy::ReadDisabled,
    ] {
        let selected = select_read_replicas(
            [ReadReplicaCandidate::new("east", true, "east-target")],
            &policy,
        )
        .unwrap();

        assert!(selected.is_empty());
    }
}

#[tokio::test]
async fn readiness_selection_picks_first_ready_candidate() {
    let selection = select_ready_read_replica(["east", "west"], |candidate| async move {
        if candidate == "west" {
            return ReadReplicaProbeResult::Ready(ReadyReadReplica {
                name: candidate.to_owned(),
                repo_prefix: "org/repo".to_owned(),
                target: "west-target",
                primary_generation: Some(7),
                replica_generation: Some(7),
            });
        }
        ReadReplicaProbeResult::Fallback(ReadReplicaFallback {
            name: candidate.to_owned(),
            repo_prefix: "org/repo".to_owned(),
            target: candidate,
            primary_generation: Some(7),
            replica_generation: Some(6),
            reason: Some("replica behind primary".to_owned()),
        })
    })
    .await;

    match selection {
        ReadReplicaSelection::Replica {
            selected,
            fallbacks,
        } => {
            assert_eq!(selected.target, "west-target");
            assert_eq!(fallbacks.len(), 1);
            assert_eq!(fallbacks[0].target, "east");
        }
        ReadReplicaSelection::Primary { .. } => panic!("expected ready replica"),
    }
}

#[test]
fn readiness_options_default_trusts_cache() {
    let options = ReadinessCheckOptions::default();

    assert!(!options.bypass_cache);
    assert_eq!(options.cache_ttl_ms, DEFAULT_READINESS_CACHE_TTL_MS);
    assert!(options.max_object_probes.is_none());
}

#[test]
fn readiness_options_sampled_forces_deep_limited_probe() {
    let options = ReadinessCheckOptions::sampled(8);

    assert!(options.bypass_cache);
    assert_eq!(options.max_object_probes, Some(8));
}

async fn capsule_view(
    router: &StoreLayout<Store>,
    repository_id: &str,
) -> crate::capsule_protocol::CapsuleRepositoryView {
    let root =
        RootRecord::encode(RepositoryRoot::initial(repository_id, "refs/heads/main").unwrap())
            .unwrap();
    create_root(router, root).await.unwrap();
    crate::capsule_protocol::open_view(
        router,
        crate::capsule_protocol::CapsuleReadLimits {
            max_capsule_bytes: 1024 * 1024,
            max_frontier_bytes: 1024 * 1024,
        },
    )
    .await
    .unwrap()
}

async fn capsule_catalog_view(
    router: &StoreLayout<Store>,
    catalog: &PointerCatalog,
) -> crate::capsule_protocol::CapsuleRepositoryView {
    use crab_metadata::capsule_protocol::{
        Capsule, CapsulePointer, CapsuleRefEdit, CapsuleRun, CapsuleSection, CapsuleSectionKind,
        CapsuleTransaction,
    };
    let initial =
        RootRecord::encode(RepositoryRoot::initial(&"1".repeat(64), "refs/heads/main").unwrap())
            .unwrap();
    let oid = "2".repeat(40);
    let transaction = CapsuleTransaction::new(
        initial.digest(),
        vec![CapsuleRefEdit::new(
            "refs/heads/main",
            None,
            Some(oid.clone()),
            None,
        )],
    )
    .unwrap();
    let capsule = Capsule::build(
        &transaction,
        Vec::new(),
        vec![CapsuleSection::new(
            CapsuleSectionKind::CatalogDelta,
            catalog.encode_delta().unwrap(),
        )],
    )
    .unwrap();
    let run = CapsuleRun::leaf(capsule).unwrap();
    router
        .store()
        .create_strict(&router.capsule_path(run.hash()), run.bytes().clone())
        .await
        .unwrap();
    let transaction_id = run.transaction_ids()[0].clone();
    let pointer = CapsulePointer::new(
        run.hash(),
        run.bytes().len() as u64,
        run.control_offset(),
        run.control_size(),
        run.footer_hash(),
        run.level(),
        run.transaction_ids(),
        run.newest_base_root_digest(),
    )
    .unwrap();
    let root = initial
        .root()
        .advance(
            initial.digest(),
            std::collections::BTreeMap::from([("refs/heads/main".to_owned(), oid)]),
            std::collections::BTreeMap::new(),
            vec![pointer],
            &transaction_id,
        )
        .unwrap();
    let root = RootRecord::encode(root).unwrap();
    router
        .store()
        .create_strict(&router.capsule_root_path(), root.bytes().clone())
        .await
        .unwrap();
    crate::capsule_protocol::open_view(
        router,
        crate::capsule_protocol::CapsuleReadLimits {
            max_capsule_bytes: 1024 * 1024,
            max_frontier_bytes: 1024 * 1024,
        },
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn capsule_readiness_requires_the_exact_primary_view() {
    let (_primary_store, primary_router) = memory_store_with_layout("org/repo");
    let (_replica_store, replica_router) = memory_store_with_layout("org/repo");
    let primary = capsule_view(&primary_router, &"1".repeat(64)).await;
    capsule_view(&replica_router, &"1".repeat(64)).await;

    let readiness = check_capsule_read_replica_readiness(
        &primary,
        &replica_router,
        ReadinessCheckOptions::deep(),
    )
    .await
    .unwrap();

    assert!(readiness.ready);
    assert_eq!(
        readiness.primary_state_digest,
        readiness.replica_state_digest
    );
}

#[tokio::test]
async fn capsule_readiness_rejects_a_different_authenticated_view() {
    let (_primary_store, primary_router) = memory_store_with_layout("org/repo");
    let (_replica_store, replica_router) = memory_store_with_layout("org/repo");
    let primary = capsule_view(&primary_router, &"1".repeat(64)).await;
    capsule_view(&replica_router, &"2".repeat(64)).await;

    let readiness = check_capsule_read_replica_readiness(
        &primary,
        &replica_router,
        ReadinessCheckOptions::deep(),
    )
    .await
    .unwrap();

    assert!(!readiness.ready);
    assert_eq!(
        readiness.reason.as_deref(),
        Some("replica capsule view differs from primary")
    );
}

#[tokio::test]
async fn capsule_readiness_rejects_wrong_external_object_size() {
    let (store, router) = memory_store_with_layout("org/repo");
    let hash = "1".repeat(64);
    let mut catalog = PointerCatalog::new();
    catalog
        .insert_xorb(
            hash.clone(),
            XorbCatalogEntry::new(4, "2".repeat(64), Vec::new()),
        )
        .unwrap();
    let hash = parse_merkle_hash(&hash, "xorb").unwrap();
    store
        .put(&router.xorb_path(&hash), Bytes::from_static(b"bad"))
        .await
        .unwrap();
    let mut stats = ReadinessProbeStats::default();

    let gap =
        capsule_pointer_object_gap(&router, &catalog, &mut stats, ReadinessCheckOptions::deep())
            .await
            .unwrap();

    assert!(gap.is_some_and(|reason| reason.contains("size mismatch")));
    assert_eq!(stats.object_read_count, 1);
}

#[tokio::test]
async fn capsule_readiness_rejects_same_size_corrupt_xorb() {
    let (store, router) = memory_store_with_layout("org/repo");
    let hash = "1".repeat(64);
    let mut catalog = PointerCatalog::new();
    catalog
        .insert_xorb(
            hash.clone(),
            XorbCatalogEntry::new(4, "2".repeat(64), Vec::new()),
        )
        .unwrap();
    let hash = parse_merkle_hash(&hash, "xorb").unwrap();
    store
        .put(&router.xorb_path(&hash), Bytes::from_static(b"bad!"))
        .await
        .unwrap();
    let mut stats = ReadinessProbeStats::default();

    let gap =
        capsule_pointer_object_gap(&router, &catalog, &mut stats, ReadinessCheckOptions::deep())
            .await
            .unwrap();

    assert!(gap.is_some_and(|reason| reason.contains("body hash mismatch")));
    assert_eq!(stats.object_read_count, 1);
}

#[tokio::test]
async fn capsule_readiness_verifies_complete_pointer_closure() {
    let (store, router) = memory_store_with_layout("org/repo");
    let chunk = Chunk::new(Bytes::from_static(b"replica readiness"));
    let mut builder = XorbBuilder::new();
    builder.push(&chunk, RunId(1)).unwrap();
    let xorb = builder.finalize().unwrap().pop().unwrap();
    let mut writer = ShardWriter::new();
    writer
        .add_xorb(Arc::new(MDBXorbInfo {
            metadata: XorbChunkSequenceHeader::new(xorb.hash, 1usize, chunk.data.len()),
            chunks: vec![XorbChunkSequenceEntry::new(
                chunk.hash,
                chunk.data.len(),
                0u32,
            )],
        }))
        .unwrap();
    let (shard_body, shard_hash) = writer.finalize().unwrap();
    store
        .put(&router.xorb_path(&xorb.hash), xorb.bytes.clone())
        .await
        .unwrap();
    store
        .put(
            &router.shard_path(&shard_hash),
            Bytes::from(shard_body.clone()),
        )
        .await
        .unwrap();
    let mut catalog = PointerCatalog::new();
    catalog
        .insert_xorb(
            xorb.hash.hex(),
            XorbCatalogEntry::new(
                xorb.bytes.len() as u64,
                blake3::hash(&xorb.bytes).to_hex().to_string(),
                vec![XorbChunkEntry::new(
                    chunk.hash.hex(),
                    chunk.data.len() as u32,
                )],
            ),
        )
        .unwrap();
    catalog
        .insert_shard(
            shard_hash.hex(),
            ShardCatalogEntry::new(shard_body.len() as u64, vec![xorb.hash.hex()]),
        )
        .unwrap();
    let mut stats = ReadinessProbeStats::default();

    let gap =
        capsule_pointer_object_gap(&router, &catalog, &mut stats, ReadinessCheckOptions::deep())
            .await
            .unwrap();

    assert!(gap.is_none());
    assert_eq!(stats.object_read_count, 2);

    let primary = capsule_catalog_view(&router, &catalog).await;
    let readiness =
        check_capsule_read_replica_readiness(&primary, &router, ReadinessCheckOptions::deep())
            .await
            .unwrap();
    assert!(readiness.ready);
    assert_eq!(readiness.stats.object_read_count, 2);
    store.delete(&router.xorb_path(&xorb.hash)).await.unwrap();
    let sampled =
        check_capsule_read_replica_readiness(&primary, &router, ReadinessCheckOptions::sampled(1))
            .await
            .unwrap();
    assert!(sampled.ready);
    assert_eq!(sampled.stats.object_read_count, 1);
    let complete =
        check_capsule_read_replica_readiness(&primary, &router, ReadinessCheckOptions::deep())
            .await
            .unwrap();
    assert!(!complete.ready);
    assert_eq!(complete.stats.object_read_count, 2);
    assert!(complete.reason.unwrap().contains("xorb missing"));
}

#[tokio::test]
async fn catalog_body_verification_cancellation_interrupts_pending_origin_read() {
    use object_store::throttle::{ThrottleConfig, ThrottledStore};
    use std::sync::Arc;
    use std::time::Duration;
    let (_store, router) = memory_store_with_layout("org/repo");
    let mut catalog = PointerCatalog::new();
    catalog
        .insert_file(
            "a".repeat(64),
            crab_metadata::capsule_protocol::FileCatalogEntry::new(3, "b".repeat(64)),
        )
        .unwrap();
    catalog
        .insert_shard(
            "b".repeat(64),
            crab_metadata::capsule_protocol::ShardCatalogEntry::new(7, Vec::new()),
        )
        .unwrap();
    let view = capsule_catalog_view(&router, &catalog).await;
    let inspection = view.pointer_catalog_inspection().await.unwrap();
    let slow = StoreLayout::new(
        Store::new(Arc::new(ThrottledStore::new(
            Arc::clone(router.store().inner()),
            ThrottleConfig {
                wait_get_per_call: Duration::from_secs(10),
                ..Default::default()
            },
        ))),
        router.repo_prefix().to_owned(),
    );
    let cancel = tokio_util::sync::CancellationToken::new();
    let verification = verify_capsule_pointer_inspection(&slow, inspection, &cancel);
    tokio::pin!(verification);
    assert!(
        tokio::time::timeout(Duration::from_millis(20), &mut verification)
            .await
            .is_err()
    );
    cancel.cancel();
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(1), &mut verification)
            .await
            .unwrap(),
        Err(ReadError::Cancelled)
    ));
}

#[tokio::test]
async fn sampled_capsule_readiness_requires_complete_metadata_before_any_payload_probe() {
    let (_store, router) = memory_store_with_layout("org/repo");
    let mut catalog = PointerCatalog::new();
    catalog
        .insert_file(
            "a".repeat(64),
            crab_metadata::capsule_protocol::FileCatalogEntry::new(3, "b".repeat(64)),
        )
        .unwrap();
    let primary = capsule_catalog_view(&router, &catalog).await;
    let result = check_capsule_read_replica_readiness(
        &primary,
        &router,
        ReadinessCheckOptions {
            max_object_probes: Some(0),
            ..ReadinessCheckOptions::deep()
        },
    )
    .await;
    assert!(matches!(
        result,
        Err(ReadError::Metadata(
            crab_metadata::error::MetadataError::CorruptObject { .. }
        ))
    ));
}

#[tokio::test]
async fn capsule_readiness_rejects_hash_matching_invalid_shard_bytes() {
    let (store, router) = memory_store_with_layout("org/repo");
    let body = Bytes::from_static(b"not a shard");
    let mut hashed = crab_xet::hash::HashedWrite::new(std::io::sink());
    hashed.write_all(&body).unwrap();
    let hash = hashed.hash();
    store
        .put(&router.shard_path(&hash), body.clone())
        .await
        .unwrap();
    let mut catalog = PointerCatalog::new();
    catalog
        .insert_shard(
            hash.hex(),
            ShardCatalogEntry::new(body.len() as u64, Vec::new()),
        )
        .unwrap();
    let mut stats = ReadinessProbeStats::default();

    let error =
        capsule_pointer_object_gap(&router, &catalog, &mut stats, ReadinessCheckOptions::deep())
            .await
            .unwrap_err();

    assert!(matches!(error, ReadError::Xet(_)));
    assert_eq!(stats.object_read_count, 1);
}

#[test]
fn probe_result_conversion_keeps_readiness_shape_owned() {
    let lagging = ReadReplicaReadiness::ready(9, 8, ReadinessProbeStats::default());
    assert_eq!(lagging.lag_generations, Some(1));

    let ready = ReadReplicaProbeResult::from_readiness(
        "west",
        "org/repo",
        "ready-target",
        "fallback-target",
        ReadReplicaReadiness::ready(9, 9, ReadinessProbeStats::default()),
    );

    match ready {
        ReadReplicaProbeResult::Ready(selected) => {
            assert_eq!(selected.name, "west");
            assert_eq!(selected.target, "ready-target");
            assert_eq!(selected.primary_generation, Some(9));
            assert_eq!(selected.replica_generation, Some(9));
        }
        ReadReplicaProbeResult::Fallback(_) => panic!("expected ready replica"),
    }

    let fallback = ReadReplicaProbeResult::from_readiness(
        "east",
        "org/repo",
        "ready-target",
        "fallback-target",
        ReadReplicaReadiness::not_ready(
            9,
            Some(8),
            "replica manifest is stale",
            ReadinessProbeStats::default(),
        ),
    );

    match fallback {
        ReadReplicaProbeResult::Fallback(fallback) => {
            assert_eq!(fallback.name, "east");
            assert_eq!(fallback.target, "fallback-target");
            assert_eq!(fallback.primary_generation, Some(9));
            assert_eq!(fallback.replica_generation, Some(8));
            assert_eq!(
                fallback.reason.as_deref(),
                Some("replica manifest is stale")
            );
        }
        ReadReplicaProbeResult::Ready(_) => panic!("expected fallback"),
    }
}

#[tokio::test]
async fn readiness_selection_falls_back_to_primary() {
    let selection = select_ready_read_replica(["east", "west"], |candidate| async move {
        ReadReplicaProbeResult::<&'static str, _>::Fallback(ReadReplicaFallback {
            name: candidate.to_owned(),
            repo_prefix: "org/repo".to_owned(),
            target: candidate,
            primary_generation: Some(7),
            replica_generation: Some(6),
            reason: Some("replica behind primary".to_owned()),
        })
    })
    .await;

    match selection {
        ReadReplicaSelection::Primary { fallbacks } => {
            assert_eq!(fallbacks.len(), 2);
            assert_eq!(fallbacks[0].target, "east");
            assert_eq!(fallbacks[1].target, "west");
        }
        ReadReplicaSelection::Replica { .. } => panic!("expected primary fallback"),
    }
}

#[tokio::test]
async fn read_store_choice_skips_probe_for_primary_policy() {
    let choice: ReadStoreChoice<&str, &str, &str> = select_read_store_choice(
        "primary-target",
        [ReadReplicaCandidate::new("east", true, "east-target")],
        &ReadRoutingPolicy::PreferPrimary,
        |_| async {
            panic!("primary policy must not probe replicas");
        },
    )
    .await
    .unwrap();

    match choice {
        ReadStoreChoice::Primary { primary, fallbacks } => {
            assert_eq!(primary, "primary-target");
            assert!(fallbacks.is_empty());
        }
        ReadStoreChoice::Replica { .. } => panic!("expected primary"),
    }
}

#[tokio::test]
async fn read_store_choice_returns_ready_replica_with_fallbacks() {
    let choice = select_read_store_choice(
        "primary-target",
        [
            ReadReplicaCandidate::new("east", true, "east-target"),
            ReadReplicaCandidate::new("west", true, "west-target"),
        ],
        &ReadRoutingPolicy::PreferLocal,
        |candidate| async move {
            if candidate == "west-target" {
                return ReadReplicaProbeResult::Ready(ReadyReadReplica {
                    name: "west".to_owned(),
                    repo_prefix: "org/repo".to_owned(),
                    target: candidate,
                    primary_generation: Some(2),
                    replica_generation: Some(2),
                });
            }
            ReadReplicaProbeResult::Fallback(ReadReplicaFallback {
                name: "east".to_owned(),
                repo_prefix: "org/repo".to_owned(),
                target: candidate,
                primary_generation: Some(2),
                replica_generation: Some(1),
                reason: Some("replica behind primary".to_owned()),
            })
        },
    )
    .await
    .unwrap();

    match choice {
        ReadStoreChoice::Replica {
            selected,
            fallbacks,
        } => {
            assert_eq!(selected.target, "west-target");
            assert_eq!(fallbacks.len(), 1);
            assert_eq!(fallbacks[0].target, "east-target");
        }
        ReadStoreChoice::Primary { .. } => panic!("expected ready replica"),
    }
}

#[test]
fn read_store_target_converts_to_primary_selection() {
    let selection = ReadStoreTarget::new("store", "router").into_primary_selection();

    assert_eq!(selection.store, "store");
    assert_eq!(selection.router, "router");
    assert_eq!(selection.source, ReadSource::Primary);
}

#[test]
fn read_store_target_converts_to_replica_selection() {
    let selection = ReadStoreSelection::replica("store", "router", "west");

    assert_eq!(selection.store, "store");
    assert_eq!(selection.router, "router");
    assert_eq!(
        selection.source,
        ReadSource::Replica {
            name: "west".to_owned()
        }
    );
}

fn memory_store_with_layout(repo_prefix: &str) -> (Store, StoreLayout<Store>) {
    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store.clone(), repo_prefix.to_owned());
    (store, router)
}
