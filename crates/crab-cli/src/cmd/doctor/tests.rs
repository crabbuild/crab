use super::*;

use crab_cache::path_class::cache_route_contract;
use crab_staging::stream::{StreamStageProgress, stage_file_streaming_as};
use crab_staging::{PublicationIntentEntry, StagingArea, StagingAreaReadOnly};

#[test]
fn check_git_version_succeeds() {
    let result = check_git_version();
    // Git should be installed in the test environment.
    assert_ne!(result.status, CheckStatus::Fail);
}

#[test]
fn check_git_repo_outside_repo() {
    let dir = tempfile::tempdir().unwrap();
    let result = check_git_repo(dir.path());
    assert_eq!(result.status, CheckStatus::Warn);
}

#[test]
fn check_git_repo_inside_repo() {
    let dir = tempfile::tempdir().unwrap();
    Command::new("git")
        .args(["init", "--initial-branch=main"])
        .current_dir(dir.path())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();

    let result = check_git_repo(dir.path());
    assert_eq!(result.status, CheckStatus::Ok);
}

#[test]
fn check_filter_driver_not_configured() {
    let dir = tempfile::tempdir().unwrap();
    Command::new("git")
        .args(["init", "--initial-branch=main"])
        .current_dir(dir.path())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();

    let result = check_filter_driver(dir.path());
    // If the user has crab installed globally, the git drivers
    // will be found even in a fresh repo. Both Ok and Fail are valid
    // depending on the test environment.
    assert!(
        result.status == CheckStatus::Fail || result.status == CheckStatus::Ok,
        "expected Fail or Ok, got {:?}: {}",
        result.status,
        result.detail,
    );
}

#[test]
fn check_gitattributes_missing() {
    let dir = tempfile::tempdir().unwrap();
    let result = check_gitattributes(dir.path());
    assert_eq!(result.status, CheckStatus::Warn);
}

#[test]
fn check_gitattributes_with_patterns() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(".gitattributes"),
        "*.bin filter=crab diff=crab merge=crab -text\n",
    )
    .unwrap();

    let result = check_gitattributes(dir.path());
    assert_eq!(result.status, CheckStatus::Ok);
    assert!(result.detail.contains("1 crab pattern"));
}

#[test]
fn check_gitattributes_no_crab_patterns() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(".gitattributes"), "*.txt text\n").unwrap();

    let result = check_gitattributes(dir.path());
    assert_eq!(result.status, CheckStatus::Warn);
}

#[test]
fn check_remote_url_missing() {
    let dir = tempfile::tempdir().unwrap();
    let result = check_remote_url(dir.path());
    assert_eq!(result.status, CheckStatus::Warn);
}

#[test]
fn check_remote_url_valid() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("crab.toml"),
        "[remote]\nurl = \"crab://bucket/repo\"\n",
    )
    .unwrap();

    let result = check_remote_url(dir.path());
    assert_eq!(result.status, CheckStatus::Ok);
    assert!(result.detail.contains("crab://bucket/repo"));
}

#[test]
fn check_remote_url_invalid() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("crab.toml"),
        "[remote]\nurl = \"https://not-crab\"\n",
    )
    .unwrap();

    let result = check_remote_url(dir.path());
    assert_eq!(result.status, CheckStatus::Fail);
}

#[test]
fn bucket_not_found_names_the_bucket_and_next_action() {
    let result = remote_access_failure(
        "team-data",
        None,
        &CrabError::NotFound {
            path: "models".into(),
        },
    );

    assert_eq!(result.status, CheckStatus::Fail);
    assert!(result.detail.contains("bucket 'team-data' not found"));
    assert!(result.detail.contains("create it"));
}

#[test]
fn repository_not_found_is_distinct_from_bucket_not_found() {
    let result = remote_access_failure(
        "team-data",
        Some("models"),
        &CrabError::NotFound {
            path: "models/layout".into(),
        },
    );

    assert_eq!(result.status, CheckStatus::Fail);
    assert!(
        result
            .detail
            .contains("repository 'models' in bucket 'team-data' is not initialized")
    );
    assert!(result.detail.contains("crab configure"));
}

#[test]
fn permission_failure_names_the_denied_scope() {
    let result = remote_access_failure(
        "team-data",
        Some("models"),
        &CrabError::Forbidden {
            path: "models/layout".into(),
        },
    );

    assert_eq!(result.status, CheckStatus::Fail);
    assert!(result.detail.contains("repository 'models'"));
    assert!(result.detail.contains("active identity"));
}

#[tokio::test]
async fn remote_repository_authority_accepts_v2_without_v1_layout() {
    use object_store::memory::InMemory;
    use std::sync::Arc;

    let store = crate::storage::Store::new(Arc::new(InMemory::new()));
    let router = crate::storage::StoreLayout::new(store.clone(), "org/repo".to_owned());
    let layout =
        crab_storage::StoreLayout::new(store.as_storage().clone(), router.repo_prefix().to_owned());
    crab_write::capsule_protocol::initialize(&layout, &"1".repeat(64), "refs/heads/main")
        .await
        .unwrap();

    let authority = remote_repository_authority(&store, &router).await.unwrap();

    assert_eq!(authority, "capsule v2 generation 0");
    assert!(store.head(&router.layout_descriptor_path()).await.is_err());
}

#[tokio::test]
async fn remote_repository_authority_rejects_v1_layout() {
    use object_store::memory::InMemory;
    use std::sync::Arc;

    let store = crate::storage::Store::new(Arc::new(InMemory::new()));
    let router = crate::storage::StoreLayout::new(store.clone(), "org/repo".to_owned());
    crate::core::remote_layout::initialize(&store, &router)
        .await
        .unwrap();

    assert!(matches!(
        remote_repository_authority(&store, &router).await,
        Err(CrabError::NotFound { .. })
    ));
}

#[tokio::test]
async fn remote_repository_authority_does_not_hide_corrupt_v2_with_v1_layout() {
    use bytes::Bytes;
    use object_store::memory::InMemory;
    use std::sync::Arc;

    let store = crate::storage::Store::new(Arc::new(InMemory::new()));
    let router = crate::storage::StoreLayout::new(store.clone(), "org/repo".to_owned());
    let layout =
        crab_storage::StoreLayout::new(store.as_storage().clone(), router.repo_prefix().to_owned());
    crab_write::capsule_protocol::initialize(&layout, &"1".repeat(64), "refs/heads/main")
        .await
        .unwrap();
    crate::core::remote_layout::initialize(&store, &router)
        .await
        .unwrap();
    store
        .put_overwrite(
            &router.capsule_root_path(),
            Bytes::from_static(b"corrupt v2 root"),
        )
        .await
        .unwrap();

    let error = remote_repository_authority(&store, &router)
        .await
        .unwrap_err();
    assert!(matches!(error, CrabError::CorruptObject { .. }));
    let result = remote_access_failure("bucket", Some("org/repo"), &error);
    assert_eq!(result.status, CheckStatus::Fail);
    assert!(result.detail.contains("run `crab fsck`"));
}

#[tokio::test]
async fn check_staging_no_dir() {
    let dir = tempfile::tempdir().unwrap();
    let result = check_staging(dir.path()).await;
    assert_eq!(result.status, CheckStatus::Ok);
}

#[tokio::test(flavor = "multi_thread")]
async fn check_staging_distinguishes_safe_snapshot_pin_from_leak() {
    let dir = tempfile::tempdir().unwrap();
    let staging_root = dir.path().join(".crab/staging");
    let logical_path = Path::new("models/model.bin");
    let first_source = dir.path().join("first-source.bin");
    let second_source = dir.path().join("second-source.bin");
    std::fs::write(&first_source, vec![0x41; 256 * 1024]).unwrap();
    std::fs::write(&second_source, vec![0x42; 256 * 1024]).unwrap();

    let staging = StagingArea::open(staging_root.clone()).await.unwrap();
    let first = stage_file_streaming_as(
        &first_source,
        dir.path(),
        logical_path,
        &staging,
        StreamStageProgress::default(),
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    staging.mark_batch_published(&first.batch_id).unwrap();
    staging.close().await.unwrap();

    let reader = StagingAreaReadOnly::open(staging_root.clone())
        .await
        .unwrap();
    reader
        .create_push_snapshot("doctor-push", std::slice::from_ref(&first.recipe))
        .unwrap();
    drop(reader);

    let staging = StagingArea::open(staging_root).await.unwrap();
    let second = stage_file_streaming_as(
        &second_source,
        dir.path(),
        logical_path,
        &staging,
        StreamStageProgress::default(),
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    staging.mark_batch_published(&second.batch_id).unwrap();
    staging.close().await.unwrap();

    let result = check_staging(dir.path()).await;
    assert_eq!(result.status, CheckStatus::Warn);
    assert!(result.detail.contains("1 superseded lease pin"));
    assert!(result.detail.contains("retaining"));
    assert!(result.detail.contains("safely"));
}

#[tokio::test(flavor = "multi_thread")]
async fn check_staging_reports_unpublished_batch_and_ambiguous_intent() {
    let dir = tempfile::tempdir().unwrap();
    let staging_root = dir.path().join(".crab/staging");
    let staging = StagingArea::open(staging_root.clone()).await.unwrap();
    staging.create_batch().unwrap();
    staging.close().await.unwrap();

    let result = check_staging(dir.path()).await;
    assert_eq!(result.status, CheckStatus::Warn);
    assert!(result.detail.contains("unpublished staging batch"));

    let source = dir.path().join("intent-source.bin");
    std::fs::write(&source, vec![0x51; 128 * 1024]).unwrap();
    let staging = StagingArea::open(staging_root).await.unwrap();
    let staged = stage_file_streaming_as(
        &source,
        dir.path(),
        Path::new("models/intent.bin"),
        &staging,
        StreamStageProgress::default(),
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    staging
        .create_publication_intent(&[PublicationIntentEntry {
            batch_id: staged.batch_id,
            path: PathBuf::from("models/intent.bin"),
            expected_pointer_oid: "expected-pointer".to_owned(),
            previous_index_state: "absent".to_owned(),
        }])
        .unwrap();
    staging.close().await.unwrap();

    let result = check_staging(dir.path()).await;
    assert_eq!(result.status, CheckStatus::Fail);
    assert!(result.detail.contains("unresolved Git-index publication"));
    assert!(result.detail.contains("rerun `crab add`"));
}

#[tokio::test]
async fn check_cache_nonexistent() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("missing");
    let report = inspect_cache(&root, 1024, &CancellationToken::new())
        .await
        .unwrap();
    let checks = cache_checks(&report);
    assert_eq!(checks[0].status, CheckStatus::Ok);
    assert!(!root.exists());
}

#[test]
fn cache_service_auth_label_redacts_secret_values() {
    let psk = cache_service_auth_label(&ServiceAuth::Psk("super-secret-psk".to_string()));
    assert!(psk.starts_with("psk"));
    assert!(!psk.contains("super-secret-psk"));

    let bearer = cache_service_auth_label(&ServiceAuth::Bearer("secret-token".to_string()));
    assert!(bearer.starts_with("bearer"));
    assert!(!bearer.contains("secret-token"));
}

#[test]
fn cache_service_mode_label_matches_config_values() {
    assert_eq!(cache_service_mode_label(ServiceMode::Cache), "cache");
    assert_eq!(cache_service_mode_label(ServiceMode::Dedup), "dedup");
    assert_eq!(
        cache_service_mode_label(ServiceMode::CacheAndDedup),
        "cache+dedup"
    );
}

#[test]
fn cache_service_doctor_timeout_covers_readiness_probe_budget() {
    assert!(CACHE_SERVICE_DOCTOR_HTTP_TIMEOUT > Duration::from_secs(3));
}

#[test]
fn cache_service_auth_probe_accepts_not_found_as_reachable() {
    let result = cache_service_auth_probe_result(
        "http://cache.local",
        ServiceMode::CacheAndDedup,
        &ServiceAuth::None,
        reqwest::StatusCode::NOT_FOUND,
    );

    assert_eq!(result.status, CheckStatus::Ok);
    assert!(result.detail.contains("object route reachable"));
}

#[test]
fn cache_service_auth_probe_rejects_forbidden_credentials() {
    let result = cache_service_auth_probe_result(
        "http://cache.local",
        ServiceMode::CacheAndDedup,
        &ServiceAuth::Psk("secret".to_owned()),
        reqwest::StatusCode::FORBIDDEN,
    );

    assert_eq!(result.status, CheckStatus::Fail);
    assert!(!result.detail.contains("secret"));
    assert!(result.detail.contains("rejected cache credentials"));
}

#[test]
fn cache_service_auth_probe_uses_mtls_failure_hint() {
    let result = cache_service_auth_probe_result(
        "https://cache.local",
        ServiceMode::CacheAndDedup,
        &ServiceAuth::Mtls,
        reqwest::StatusCode::FORBIDDEN,
    );

    assert_eq!(result.status, CheckStatus::Fail);
    assert!(result.detail.contains("service_client_cert"));
    assert!(!result.detail.contains("CRAB_CACHE_PSK"));
}

#[test]
fn cache_service_capabilities_ok_reports_limits() {
    let result = cache_service_capabilities_result(&CacheServiceCapabilitiesProbe {
        schema: Some(CACHE_SERVICE_CAPABILITIES_SCHEMA.to_owned()),
        limits: Some(CacheServiceLimitsProbe {
            max_cache_bytes: Some(4096),
            max_object_bytes: Some(8192),
        }),
        routes: Some(cache_route_contract()),
    });

    assert_eq!(result.status, CheckStatus::Ok);
    assert!(result.detail.contains("schema v1"));
    assert!(result.detail.contains("cache limit 4.0 KB"));
    assert!(result.detail.contains("object limit 8.0 KB"));
}

#[test]
fn cache_service_capabilities_rejects_wrong_schema() {
    let result = cache_service_capabilities_result(&CacheServiceCapabilitiesProbe {
        schema: Some("wrong".to_owned()),
        limits: Some(CacheServiceLimitsProbe {
            max_cache_bytes: Some(4096),
            max_object_bytes: Some(8192),
        }),
        routes: Some(cache_route_contract()),
    });

    assert_eq!(result.status, CheckStatus::Fail);
    assert!(result.detail.contains("unexpected capabilities schema"));
}

#[test]
fn cache_service_capabilities_rejects_missing_limits() {
    let result = cache_service_capabilities_result(&CacheServiceCapabilitiesProbe {
        schema: Some(CACHE_SERVICE_CAPABILITIES_SCHEMA.to_owned()),
        limits: None,
        routes: Some(cache_route_contract()),
    });

    assert_eq!(result.status, CheckStatus::Fail);
    assert!(result.detail.contains("limits missing"));
}

#[test]
fn cache_service_capabilities_rejects_zero_object_limit() {
    let snapshot = CacheServiceCapabilitiesProbe {
        schema: Some(CACHE_SERVICE_CAPABILITIES_SCHEMA.to_owned()),
        limits: Some(CacheServiceLimitsProbe {
            max_cache_bytes: Some(4096),
            max_object_bytes: Some(0),
        }),
        routes: Some(cache_route_contract()),
    };

    assert!(!cache_service_capabilities_are_valid(&snapshot));
    let result = cache_service_capabilities_result(&snapshot);
    assert_eq!(result.status, CheckStatus::Fail);
    assert!(result.detail.contains("max_object_bytes must be positive"));
}

#[test]
fn cache_service_capabilities_rejects_missing_route_contract() {
    let snapshot = CacheServiceCapabilitiesProbe {
        schema: Some(CACHE_SERVICE_CAPABILITIES_SCHEMA.to_owned()),
        limits: Some(CacheServiceLimitsProbe {
            max_cache_bytes: Some(4096),
            max_object_bytes: Some(8192),
        }),
        routes: None,
    };

    assert!(!cache_service_capabilities_are_valid(&snapshot));
    let result = cache_service_capabilities_result(&snapshot);
    assert_eq!(result.status, CheckStatus::Fail);
    assert!(result.detail.contains("route contract missing"));
}

fn authz_probe(read: bool, write: bool, dedup: bool, admin: bool) -> CacheServiceAuthzProbe {
    CacheServiceAuthzProbe {
        schema: Some(CACHE_SERVICE_AUTHZ_SCHEMA.to_string()),
        repo_path: Some("org/repo".to_string()),
        policy_configured: Some(true),
        actions: Some(CacheServiceAuthzActionsProbe {
            read: Some(read),
            write: Some(write),
            dedup: Some(dedup),
            admin: Some(admin),
        }),
    }
}

#[test]
fn cache_service_authz_ok_reports_action_matrix() {
    let result = cache_service_authz_result(
        ServiceMode::CacheAndDedup,
        true,
        &authz_probe(true, true, true, true),
    );

    assert_eq!(result.status, CheckStatus::Ok);
    assert!(result.detail.contains("read true"));
    assert!(result.detail.contains("write true"));
    assert!(result.detail.contains("dedup true"));
    assert!(result.detail.contains("admin true"));
}

#[test]
fn cache_service_authz_warns_when_only_admin_missing() {
    let result = cache_service_authz_result(
        ServiceMode::CacheAndDedup,
        true,
        &authz_probe(true, true, true, false),
    );

    assert_eq!(result.status, CheckStatus::Warn);
    assert!(result.detail.contains("admin denied"));
}

#[test]
fn cache_service_authz_fails_when_required_action_missing() {
    let result = cache_service_authz_result(
        ServiceMode::CacheAndDedup,
        true,
        &authz_probe(true, false, true, true),
    );

    assert_eq!(result.status, CheckStatus::Fail);
    assert!(result.detail.contains("missing required action(s): write"));
}

#[test]
fn cache_service_active_probe_path_uses_remote_repo_scope() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("crab.toml"),
        "[remote]\nurl = \"crab://bucket/org/repo\"\n",
    )
    .unwrap();

    let probe = build_cache_service_active_probe(dir.path()).unwrap();

    assert!(probe.path.starts_with("org/repo/packs/crab-doctor-probe-"));
    assert!(probe.path.ends_with(".pack"));
    assert!(
        probe
            .body
            .starts_with(b"crab doctor cache-service active probe\n")
    );
}

#[test]
fn cache_service_active_probe_requires_remote() {
    let dir = tempfile::tempdir().unwrap();

    let err = build_cache_service_active_probe(dir.path()).unwrap_err();

    assert!(err.contains("crab.toml"));
}

#[test]
fn cache_service_admin_stats_ok_reports_cache_and_dedup_state() {
    let stats = CacheServiceAdminProbe {
        total_bytes: Some(2048),
        max_bytes: Some(4096),
        limits: Some(CacheServiceLimitsProbe {
            max_cache_bytes: Some(4096),
            max_object_bytes: Some(8192),
        }),
        xorb_count: Some(2),
        shard_count: Some(1),
        pack_count: Some(0),
        metadata_count: Some(3),
        eviction: None,
        startup_integrity: None,
        runtime_integrity: None,
        traffic: None,
        dedup_index: Some(CacheServiceDedupProbe {
            indexed_chunks: 9,
            scope: "repos:org/repo".to_owned(),
            requires_repo_context: true,
            startup_rebuild: Some(CacheServiceDedupRebuildProbe {
                status: "ok".to_owned(),
                entries: 9,
                error: None,
            }),
            last_ingestion_error: None,
        }),
    };

    let result = cache_service_admin_stats_result(ServiceMode::CacheAndDedup, &stats);

    assert_eq!(result.status, CheckStatus::Ok);
    assert!(result.detail.contains("2.0 KB / 4.0 KB"));
    assert!(result.detail.contains("object limit 8.0 KB"));
    assert!(result.detail.contains("dedup 9 chunks"));
    assert!(result.detail.contains("repo-scoped"));
}

#[test]
fn cache_service_admin_stats_warns_on_dedup_rebuild_failure() {
    let stats = CacheServiceAdminProbe {
        total_bytes: Some(0),
        max_bytes: Some(4096),
        limits: None,
        xorb_count: Some(0),
        shard_count: Some(0),
        pack_count: Some(0),
        metadata_count: Some(0),
        eviction: None,
        startup_integrity: None,
        runtime_integrity: None,
        traffic: None,
        dedup_index: Some(CacheServiceDedupProbe {
            indexed_chunks: 0,
            scope: "all".to_owned(),
            requires_repo_context: false,
            startup_rebuild: Some(CacheServiceDedupRebuildProbe {
                status: "failed".to_owned(),
                entries: 0,
                error: Some("bad shard".to_owned()),
            }),
            last_ingestion_error: None,
        }),
    };

    let result = cache_service_admin_stats_result(ServiceMode::Dedup, &stats);

    assert_eq!(result.status, CheckStatus::Warn);
    assert!(result.detail.contains("rebuild failed"));
}

#[test]
fn cache_service_support_config_redacts_endpoint_and_auth_secret() {
    let mut config = Config::default();
    config.cache.service_url = Some("https://cache.internal.example:8443/team".to_owned());
    config.cache.service_auth = ServiceAuth::Psk("super-secret-psk".to_owned());

    let support =
        cache_service_support_config(&config, Some("https://cache.internal.example:8443/team"));

    assert!(support.configured);
    assert_eq!(support.service_url, "configured-redacted");
    assert_eq!(support.scheme.as_deref(), Some("https"));
    assert_eq!(support.auth, Some("psk configured"));

    let body = serde_json::to_string(&support).unwrap();
    assert!(!body.contains("cache.internal.example"));
    assert!(!body.contains("super-secret-psk"));
}

#[test]
fn cache_service_support_signals_summarize_admin_stats() {
    let stats = CacheServiceAdminProbe {
        total_bytes: Some(2048),
        max_bytes: Some(4096),
        limits: Some(CacheServiceLimitsProbe {
            max_cache_bytes: Some(4096),
            max_object_bytes: Some(8192),
        }),
        xorb_count: Some(2),
        shard_count: Some(1),
        pack_count: Some(0),
        metadata_count: Some(3),
        eviction: Some(CacheServiceEvictionProbe {
            total: 3,
            xorb: 2,
            shard: 1,
            pack: 0,
            pack_index: 0,
            metadata: 0,
        }),
        startup_integrity: Some(CacheServiceStartupIntegrityProbe {
            metadata_entries_removed: 1,
            metadata_size_corrections: 2,
            unindexed_objects_indexed: 3,
            unindexed_paths_removed: 4,
        }),
        runtime_integrity: Some(CacheServiceRuntimeIntegrityProbe {
            missing_files_repaired: 5,
            invalid_objects_evicted: 6,
            metadata_entries_recreated: 7,
        }),
        traffic: Some(CacheServiceTrafficProbe {
            cache_hits: Some(8),
            cache_misses: Some(2),
            origin_avoided_reads: Some(8),
            origin_fetches: Some(2),
            bytes_served_from_cache: Some(80),
            bytes_served_total: Some(100),
            push_warming_writes: Some(4),
            mutable_proxy_reads: Some(1),
        }),
        dedup_index: None,
    };

    let signals = cache_service_support_signals(Some(&stats));

    assert_eq!(signals.cache_hit_rate, Some(0.8));
    assert_eq!(signals.origin_fallback_rate, Some(0.2));
    assert_eq!(signals.bytes_from_cache_rate, Some(0.8));
    assert_eq!(signals.integrity_repairs, Some(28));
    assert_eq!(signals.push_warming_writes, Some(4));
    assert_eq!(signals.mutable_proxy_reads, Some(1));
    assert_eq!(signals.evicted_objects, Some(3));
}

#[test]
fn cache_service_metrics_summary_sums_selected_metrics_without_labels() {
    let totals = summarize_cache_service_metrics(
        r#"
# TYPE cache_hit_total counter
cache_hit_total{object_type="xorb"} 2
cache_hit_total{object_type="shard"} 3
origin_avoided_reads_total{object_type="xorb"} 2
origin_avoided_reads_total{object_type="shard"} 3
origin_fetch_total{object_type="xorb"} 1
mutable_path_proxy_read_total{method="GET"} 4
cache_eviction_total{object_type="xorb"} 6
cache_eviction_total{object_type="shard"} 7
cache_max_bytes 1024
cache_max_object_bytes 2048
unrelated_metric_total 99
"#,
    );

    assert_eq!(totals.get("cache_hit_total"), Some(&5.0));
    assert_eq!(totals.get("origin_avoided_reads_total"), Some(&5.0));
    assert_eq!(totals.get("origin_fetch_total"), Some(&1.0));
    assert_eq!(totals.get("mutable_path_proxy_read_total"), Some(&4.0));
    assert_eq!(totals.get("cache_eviction_total"), Some(&13.0));
    assert_eq!(totals.get("cache_max_bytes"), Some(&1024.0));
    assert_eq!(totals.get("cache_max_object_bytes"), Some(&2048.0));
    assert!(!totals.contains_key("unrelated_metric_total"));
}

#[test]
fn cache_service_auth_probe_uses_control_plane_endpoint() {
    // The support-bundle auth probe must not depend on origin storage
    // availability; origin health is reported separately by /v1/health.
    assert_eq!(CACHE_SERVICE_AUTH_PROBE_PATH, "/v1/capabilities");
    assert_eq!(
        crab_cache::path_class::classify_path(CACHE_SERVICE_AUTH_PROBE_PATH),
        crab_cache::path_class::PathClass::Mutable
    );
}

#[test]
fn format_bytes_units() {
    assert_eq!(format_bytes(500), "500 B");
    assert_eq!(format_bytes(1_048_576), "1.0 MB");
    assert_eq!(format_bytes(2_147_483_648), "2.0 GB");
}

#[test]
fn check_auth_defaults_to_static_ok() {
    // Default config uses Static provider — should return Ok.
    let result = check_auth();
    // In the test environment, Config::resolve_local() may or may not
    // find a config file. Either Ok (static) or Warn (config load) is valid.
    assert!(
        result.status == CheckStatus::Ok || result.status == CheckStatus::Warn,
        "expected Ok or Warn, got {:?}: {}",
        result.status,
        result.detail,
    );
}

#[test]
fn parse_token_expiry_future_token() {
    // Token that expires far in the future.
    let exp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 3600;
    let claims = format!(r#"{{"sub":"u1","exp":{exp}}}"#);
    let header = URL_SAFE_NO_PAD.encode(b"{\"alg\":\"RS256\"}");
    let payload = URL_SAFE_NO_PAD.encode(claims.as_bytes());
    let jwt = format!("{header}.{payload}.sig");

    let (expiry_str, is_expired) = parse_token_expiry(&jwt);
    assert!(expiry_str.is_some());
    assert!(!is_expired);
}

#[test]
fn parse_token_expiry_past_token() {
    let exp = 1000u64; // way in the past
    let claims = format!(r#"{{"sub":"u1","exp":{exp}}}"#);
    let header = URL_SAFE_NO_PAD.encode(b"{\"alg\":\"RS256\"}");
    let payload = URL_SAFE_NO_PAD.encode(claims.as_bytes());
    let jwt = format!("{header}.{payload}.sig");

    let (expiry_str, is_expired) = parse_token_expiry(&jwt);
    assert!(expiry_str.is_some());
    assert!(is_expired);
}

#[test]
fn parse_token_expiry_no_exp_claim() {
    let claims = r#"{"sub":"u1"}"#;
    let header = URL_SAFE_NO_PAD.encode(b"{\"alg\":\"RS256\"}");
    let payload = URL_SAFE_NO_PAD.encode(claims.as_bytes());
    let jwt = format!("{header}.{payload}.sig");

    let (expiry_str, is_expired) = parse_token_expiry(&jwt);
    assert!(expiry_str.is_none());
    assert!(!is_expired);
}

#[test]
fn parse_token_expiry_malformed_jwt() {
    let (expiry_str, is_expired) = parse_token_expiry("not-a-jwt");
    assert!(expiry_str.is_none());
    assert!(is_expired);
}

#[test]
fn expand_tilde_with_home() {
    let result = expand_token_cache_path("~/.config/crab/tokens/");
    assert!(!result.as_os_str().is_empty());
    // Should not start with ~ after expansion.
    assert!(!result.to_string_lossy().starts_with('~'));
}

#[test]
fn expand_tilde_without_tilde() {
    let result = expand_token_cache_path("/absolute/path");
    assert_eq!(result, PathBuf::from("/absolute/path"));
}
