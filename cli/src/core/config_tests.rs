use super::*;

fn run_git<I, S>(cwd: &Path, args: I) -> Option<std::process::Output>
where
    I: IntoIterator<Item = S>,
    S: AsRef<std::ffi::OsStr>,
{
    std::process::Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .ok()
}

#[test]
fn download_concurrency_rejects_nonfunctional_permit_counts() {
    for concurrency in [0, tokio::sync::Semaphore::MAX_PERMITS + 1] {
        let config = Config {
            download_concurrency: concurrency,
            ..Config::default()
        };
        assert!(
            matches!(config.validate_resolved(), Err(super::super::error::CrabError::Configuration { key, .. }) if key.contains("download_concurrency"))
        );
        let remote =
            serde_json::to_vec(&serde_json::json!({ "download_concurrency": concurrency }))
                .unwrap();
        assert!(
            matches!(Config::default().resolve_remote(&remote), Err(super::super::error::CrabError::Configuration { key, .. }) if key.contains("download_concurrency"))
        );
    }
    for concurrency in [1, tokio::sync::Semaphore::MAX_PERMITS] {
        let config = Config {
            download_concurrency: concurrency,
            ..Config::default()
        };
        assert!(config.validate_resolved().is_ok());
    }
}

#[test]
fn defaults_enable_all_optimizations() {
    let cfg = EngineConfig::default();
    assert!(cfg.enabled);
    assert!(cfg.shard_bloom_active());
    assert!(cfg.compress_staging_active());
    assert!(cfg.adaptive_threshold_active());
    assert!(cfg.pointer_shard_hint_active());
    assert_eq!(cfg.fastpath_min_size, 1024 * 1024);
}

#[test]
fn retired_git_fsck_switches_are_rejected() {
    for input in [
        "[receive]\nfsckObjects = false\n",
        "[receive]\nfsck_objects = false\n",
        "[uploadpack]\nfsckObjects = true\n",
        "[uploadpack]\nfsck_objects = true\n",
    ] {
        let error = toml::from_str::<ConfigOverlay>(input)
            .expect_err("retired semantic-validation switches must fail closed");
        assert!(error.to_string().contains("unknown field"));
    }
}

#[test]
fn master_switch_disables_all() {
    let cfg = EngineConfig {
        enabled: false,
        ..EngineConfig::default()
    };
    assert!(!cfg.shard_bloom_active());
    assert!(!cfg.compress_staging_active());
    assert!(!cfg.adaptive_threshold_active());
    assert!(!cfg.pointer_shard_hint_active());
    assert_eq!(cfg.effective_fastpath_min_size(), u64::MAX);
}

#[test]
fn individual_flags_respected_when_enabled() {
    let cfg = EngineConfig {
        enabled: true,
        shard_bloom: false,
        ..EngineConfig::default()
    };
    assert!(!cfg.shard_bloom_active());
    assert!(cfg.compress_staging_active());
}

// --- Config defaults ---

#[test]
fn config_default_has_sensible_values() {
    let cfg = Config::default();
    assert_eq!(cfg.chunk_threshold_bytes, 64 * 1024);
    assert!(cfg.xet_enabled);
    assert_eq!(cfg.xet_prefix, "xet");
    assert_eq!(cfg.compression, CompressionConfig::Zstd { level: 3 });
    assert!(cfg.compression_adaptive);
    assert_eq!(cfg.default_branch, "main");
    assert!(cfg.required_cli_version.is_none());
    assert_eq!(cfg.upload_concurrency, 8);
    assert_eq!(cfg.download_concurrency, 8);
    assert_eq!(cfg.operation_timeout, Duration::from_secs(300));
    assert_eq!(cfg.max_retries, 5);
    assert_eq!(cfg.cache.max_bytes, None);
    assert_eq!(cfg.shard_chunk_index_table_max_size, 64 * 1024 * 1024);
    assert_eq!(cfg.gc_grace_period, Duration::from_secs(24 * 60 * 60));
    assert_eq!(cfg.gc_delete_concurrency, 64);
    assert_eq!(cfg.gc_list_concurrency, 32);
    // Transport-gaps config defaults
    assert_eq!(cfg.repack_auto_threshold, 50);
    assert!(!cfg.push_thin_packs);
    assert_eq!(cfg.push_lock_heartbeat_interval, 100);
    assert_eq!(cfg.push_lock_ttl_secs, 300);
    assert_eq!(cfg.push_lock_wait_secs, 0);
    assert_eq!(cfg.push_max_cas_retries, 64);
    assert_eq!(cfg.xorb_target_size, 64 * 1024 * 1024);
    assert!(!cfg.adaptive_xorb_size);
    assert_eq!(cfg.min_xorb_size, 16 * 1024 * 1024);
    assert_eq!(cfg.max_xorb_size, 256 * 1024 * 1024);
    assert!(!cfg.fetch_ref_filtering);
    assert!(!cfg.fetch_object_level_filtering);
    // Split parameter defaults
    assert_eq!(cfg.min_run_tail, 1024 * 1024);
    assert!((cfg.max_xorb_overshoot_percent - 0.10).abs() < f64::EPSILON);
    assert_eq!(cfg.split_prefer_boundary, 2 * 1024 * 1024);
    assert_eq!(cfg.defrag_window_size, 10);
    assert!((cfg.min_chunks_per_range - 16.0).abs() < f64::EPSILON);
    // Remote, perf persistence defaults
    assert!(cfg.remote_url.is_none());
    assert!(cfg.remote_region.is_none());
    assert!(cfg.perf_persist);
    assert_eq!(cfg.perf_path, ".crab/perf-state.json");
}

#[test]
fn config_embeds_staging_and_perf_defaults() {
    let cfg = Config::default();
    let staging = StagingConfig::default();
    let perf = EngineConfig::default();
    assert_eq!(
        cfg.staging.segment_target_bytes,
        staging.segment_target_bytes
    );
    assert_eq!(cfg.perf.enabled, perf.enabled);
}

// --- CompressionConfig ---

#[test]
fn compression_config_default_is_zstd_3() {
    assert_eq!(
        CompressionConfig::default(),
        CompressionConfig::Zstd { level: 3 }
    );
}

#[test]
fn compression_config_display() {
    assert_eq!(CompressionConfig::None.to_string(), "none");
    assert_eq!(CompressionConfig::Zstd { level: 3 }.to_string(), "zstd(3)");
    assert_eq!(
        CompressionConfig::Zstd { level: 19 }.to_string(),
        "zstd(19)"
    );
    assert_eq!(CompressionConfig::Lz4.to_string(), "lz4");
}

// --- Config overlay and resolve ---

#[test]
fn resolve_local_with_no_files_returns_defaults() {
    let cfg = Config::resolve_local_from(None, PathBuf::from("/nonexistent"))
        .expect("should succeed with no config files");
    assert_eq!(cfg.chunk_threshold_bytes, DEFAULT_CHUNK_THRESHOLD_BYTES);
    assert!(cfg.xet_enabled);
    assert_eq!(cfg.upload_concurrency, DEFAULT_UPLOAD_CONCURRENCY);
}

#[test]
fn resolve_local_applies_user_toml() {
    let dir = tempfile::tempdir().unwrap();
    let user_toml = dir.path().join("config.toml");
    std::fs::write(
        &user_toml,
        "upload_concurrency = 16\ndefault_branch = \"develop\"\n",
    )
    .unwrap();

    let cfg = Config::resolve_local_from(Some(user_toml), PathBuf::from("/nonexistent"))
        .expect("should parse user TOML");
    assert_eq!(cfg.upload_concurrency, 16);
    assert_eq!(cfg.default_branch, "develop");
    assert_eq!(cfg.download_concurrency, DEFAULT_DOWNLOAD_CONCURRENCY);
}

#[test]
fn resolve_local_repo_overrides_user() {
    let dir = tempfile::tempdir().unwrap();
    let user_toml = dir.path().join("user.toml");
    std::fs::write(&user_toml, "upload_concurrency = 16\nmax_retries = 10\n").unwrap();

    let repo_toml = dir.path().join("repo.toml");
    std::fs::write(&repo_toml, "upload_concurrency = 4\n").unwrap();

    let cfg = Config::resolve_local_from(Some(user_toml), repo_toml).expect("should merge layers");
    assert_eq!(cfg.upload_concurrency, 4);
    assert_eq!(cfg.max_retries, 10);
}

#[test]
fn project_config_applies_shared_workflow_policy() {
    let _guard = WORKFLOW_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_workflow_env();
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("crab.toml");
    std::fs::write(
        &project,
        "[remote]\nurl = \"crab://bucket/repo\"\n\n[workflow]\nenabled = false\nparallelism = 7\n",
    )
    .unwrap();

    let config = Config::resolve_local_from_with_project(
        None,
        dir.path().join(".crab/local.toml"),
        Some(project),
    )
    .unwrap();

    assert!(!config.workflow.enabled);
    assert_eq!(config.workflow.parallelism, 7);
    clear_workflow_env();
}

#[test]
fn cdn_bindings_are_accepted_only_in_user_configuration() {
    let directory = tempfile::tempdir().unwrap();
    let user = directory.path().join("user.toml");
    let local = directory.path().join("local.toml");
    let binding = r#"
[[cdn]]
origin = "s3://models"
export_origin = "s3://approved-export"
repo_prefix = "org/models"
base_url = "https://downloads.example.com"
access = "public"
"#;
    std::fs::write(&user, binding).unwrap();
    let config = Config::resolve_local_from(Some(user.clone()), local.clone()).unwrap();
    assert_eq!(config.cdn.len(), 1);
    assert!(config.resolve_remote(br#"{"cdn":[]}"#).is_err());
    std::fs::write(&local, binding).unwrap();
    assert!(Config::resolve_local_from(Some(user), local).is_err());
}

#[test]
fn resolve_remote_merges_json_layer() {
    let cfg = Config::default();
    let json =
        br#"{"chunk_threshold_bytes":128000,"xet_enabled":false,"required_cli_version":">=0.2.0"}"#;
    let resolved = cfg.resolve_remote(json).expect("should parse remote JSON");
    assert_eq!(resolved.chunk_threshold_bytes, 128_000);
    assert!(!resolved.xet_enabled);
    assert!(resolved.required_cli_version.is_some());
}

#[test]
fn resolve_remote_empty_is_noop() {
    let cfg = Config::default();
    let resolved = cfg.resolve_remote(b"").expect("empty should succeed");
    assert_eq!(
        resolved.chunk_threshold_bytes,
        DEFAULT_CHUNK_THRESHOLD_BYTES
    );
}

#[test]
fn overlay_staging_section() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(
        &p,
        "[staging]\nsegment_target_bytes = 1048576\nauto_compact = true\nbatch_read_size = 512\n",
    )
    .unwrap();

    let cfg = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent"))
        .expect("should parse staging section");
    assert_eq!(cfg.staging.segment_target_bytes, 1_048_576);
    assert!(cfg.staging.auto_compact);
    assert_eq!(
        cfg.staging.fd_pool_size,
        StagingConfig::default().fd_pool_size
    );
    assert_eq!(cfg.staging.batch_read_size, 512);
}

#[test]
fn overlay_perf_section() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(&p, "[perf]\nenabled = false\n").unwrap();

    let cfg = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent"))
        .expect("should parse perf section");
    assert!(!cfg.perf.enabled);
    assert!(cfg.perf.shard_bloom);
}

#[test]
fn overlay_checkout_section() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(&p, "[checkout]\nlazy = true\n").unwrap();

    let cfg = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent"))
        .expect("should parse checkout section");
    assert!(cfg.checkout.lazy);
}

#[test]
fn overlay_hydrate_section() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(
        &p,
        "[hydrate]\ninclude = [\"models/**\", \"data/**\"]\nexclude = [\"data/archive/**\"]\nauto = true\ndownload_concurrency = 32\nprefetch_budget = 2147483648\n",
    )
    .unwrap();

    let cfg = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent"))
        .expect("should parse hydrate section");
    assert_eq!(cfg.hydrate.include, vec!["models/**", "data/**"]);
    assert_eq!(cfg.hydrate.exclude, vec!["data/archive/**"]);
    assert!(cfg.hydrate.auto);
    assert_eq!(cfg.hydrate.download_concurrency, 32);
    assert_eq!(cfg.hydrate.prefetch_budget, 2 * 1024 * 1024 * 1024);
}

#[test]
fn overlay_repack_section() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(&p, "[repack]\nauto_threshold = 100\n").unwrap();

    let cfg = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent"))
        .expect("should parse repack section");
    assert_eq!(cfg.repack_auto_threshold, 100);
}

#[test]
fn overlay_push_section() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(
        &p,
        "[push]\nthin_packs = true\nlock_heartbeat_interval = 60\nlock_ttl_secs = 600\nlock_wait_secs = 30\nmax_cas_retries = 128\nupload_concurrency = 32\nxorb_target_size = 134217728\n",
    )
    .unwrap();

    let cfg = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent"))
        .expect("should parse push section");
    assert!(cfg.push_thin_packs);
    assert_eq!(cfg.push_lock_heartbeat_interval, 60);
    assert_eq!(cfg.push_lock_ttl_secs, 600);
    assert_eq!(cfg.push_lock_wait_secs, 30);
    assert_eq!(cfg.push_max_cas_retries, 128);
    assert_eq!(cfg.upload_concurrency, 32);
    assert_eq!(cfg.xorb_target_size, 134_217_728);
}

#[test]
fn overlay_push_split_parameters() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(
        &p,
        "[push]\nmin_run_tail = 2097152\nmax_xorb_overshoot_percent = 0.15\nsplit_prefer_boundary = 4194304\ndefrag_window_size = 20\nmin_chunks_per_range = 8.0\n",
    )
    .unwrap();

    let cfg = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent"))
        .expect("should parse push split parameters");
    assert_eq!(cfg.min_run_tail, 2_097_152);
    assert!((cfg.max_xorb_overshoot_percent - 0.15).abs() < f64::EPSILON);
    assert_eq!(cfg.split_prefer_boundary, 4_194_304);
    assert_eq!(cfg.defrag_window_size, 20);
    assert!((cfg.min_chunks_per_range - 8.0).abs() < f64::EPSILON);
}

#[test]
fn overlay_push_adaptive_xorb_sizing() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(
        &p,
        "[push]\nadaptive_xorb_size = true\nmin_xorb_size = 33554432\nmax_xorb_size = 134217728\n",
    )
    .unwrap();

    let cfg = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent"))
        .expect("should parse push adaptive xorb sizing");
    assert!(cfg.adaptive_xorb_size);
    assert_eq!(cfg.min_xorb_size, 32 * 1024 * 1024);
    assert_eq!(cfg.max_xorb_size, 128 * 1024 * 1024);
}

#[test]
fn invalid_push_xorb_sizing_is_rejected() {
    let cases = [
        ("xorb_target_size = 0", "xorb_target_size"),
        (
            "xorb_target_size = 8388608\nmin_xorb_size = 16777216\nmax_xorb_size = 268435456",
            "xorb_target_size",
        ),
        (
            "xorb_target_size = 67108864\nmin_xorb_size = 134217728\nmax_xorb_size = 67108864",
            "max_xorb_size",
        ),
        (
            "xorb_target_size = 67108864\nmin_xorb_size = 0\nmax_xorb_size = 268435456",
            "min_xorb_size",
        ),
        (
            "xorb_target_size = 67108864\nmin_xorb_size = 16777216\nmax_xorb_size = 4294967296",
            "max_xorb_size",
        ),
        (
            "xorb_target_size = 4294967295\nmin_xorb_size = 16777216\nmax_xorb_size = 4294967295\nmax_xorb_overshoot_percent = 0.01",
            "max_xorb_overshoot_percent",
        ),
    ];

    for (toml, expected_key) in cases {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("config.toml");
        std::fs::write(&p, format!("[push]\n{toml}\n")).unwrap();

        let err = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent"))
            .expect_err("invalid push xorb sizing should fail");
        match err {
            crate::core::CrabError::Configuration { key, origin } => {
                assert_eq!(origin, "push");
                assert!(
                    key.contains(expected_key),
                    "expected key containing {expected_key}, got {key}"
                );
            }
            other => panic!("expected Configuration, got {other:?}"),
        }
    }
}

#[test]
fn invalid_push_split_tuning_is_rejected_from_remote_config() {
    let cases = [
        (
            r#"{"push":{"head_check_concurrency":0}}"#,
            "head_check_concurrency",
        ),
        (r#"{"push":{"min_concurrency":0}}"#, "min_concurrency"),
        (
            r#"{"push":{"min_concurrency":8,"max_concurrency":4}}"#,
            "max_concurrency",
        ),
        (
            r#"{"push":{"max_xorb_overshoot_percent":-0.1}}"#,
            "max_xorb_overshoot_percent",
        ),
        (r#"{"push":{"defrag_window_size":0}}"#, "defrag_window_size"),
        (
            r#"{"push":{"min_chunks_per_range":0.0}}"#,
            "min_chunks_per_range",
        ),
    ];

    for (json, expected_key) in cases {
        let err = Config::default()
            .resolve_remote(json.as_bytes())
            .expect_err("invalid remote push tuning should fail");
        match err {
            crate::core::CrabError::Configuration { key, origin } => {
                assert_eq!(origin, "push");
                assert!(
                    key.contains(expected_key),
                    "expected key containing {expected_key}, got {key}"
                );
            }
            other => panic!("expected Configuration, got {other:?}"),
        }
    }
}

#[test]
fn overlay_fetch_section() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(
        &p,
        "[fetch]\nref_filtering = true\nobject_level_filtering = true\n",
    )
    .unwrap();

    let cfg = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent"))
        .expect("should parse fetch section");
    assert!(cfg.fetch_ref_filtering);
    assert!(cfg.fetch_object_level_filtering);
}

#[test]
fn clamped_heartbeat_interval_within_range() {
    let mut cfg = Config::default();
    cfg.push_lock_heartbeat_interval = 100;
    // TTL = 300s → valid range 10..=290
    let interval = cfg.clamped_heartbeat_interval(300).unwrap();
    assert_eq!(interval, Duration::from_secs(100));
}

#[test]
fn clamped_heartbeat_interval_clamps_low() {
    let mut cfg = Config::default();
    cfg.push_lock_heartbeat_interval = 3;
    let interval = cfg.clamped_heartbeat_interval(300).unwrap();
    assert_eq!(interval, Duration::from_secs(10));
}

#[test]
fn clamped_heartbeat_interval_clamps_high() {
    let mut cfg = Config::default();
    cfg.push_lock_heartbeat_interval = 500;
    // TTL = 300s → max = 290
    let interval = cfg.clamped_heartbeat_interval(300).unwrap();
    assert_eq!(interval, Duration::from_secs(290));
}

#[test]
fn clamped_heartbeat_interval_tiny_ttl_returns_none() {
    let cfg = Config::default();
    // TTL = 20s → no valid range
    assert!(cfg.clamped_heartbeat_interval(20).is_none());
    assert!(cfg.clamped_heartbeat_interval(15).is_none());
}

#[test]
fn push_lock_ttl_without_safe_heartbeat_window_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "[push]\nlock_ttl_secs = 20\n").unwrap();

    let error = Config::resolve_local_from(Some(path), PathBuf::from("/nonexistent"))
        .expect_err("an unsafe lock TTL must fail config resolution");

    assert!(matches!(
        error,
        crate::core::error::CrabError::Configuration { key, .. }
            if key == "lock_ttl_secs must be > 20"
    ));
}

#[test]
fn checkout_and_hydrate_default_values() {
    let cfg = Config::default();
    assert!(!cfg.checkout.lazy);
    assert!(cfg.hydrate.include.is_empty());
    assert!(cfg.hydrate.exclude.is_empty());
    assert!(!cfg.hydrate.auto);
    assert_eq!(cfg.hydrate.download_concurrency, 4);
    assert_eq!(cfg.hydrate.prefetch_budget, 384 * 1024 * 1024);
}

#[test]
fn malformed_toml_returns_configuration_error() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(&p, "not valid toml [[[").unwrap();

    let err = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent"))
        .expect_err("should fail on malformed TOML");
    assert!(matches!(err, crate::core::CrabError::Configuration { .. }));
}

#[test]
fn malformed_remote_json_returns_configuration_error() {
    let err = Config::default()
        .resolve_remote(b"{bad json")
        .expect_err("should fail on malformed JSON");
    assert!(matches!(err, crate::core::CrabError::Configuration { .. }));
}

#[test]
fn unknown_toml_key_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(&p, "bogus_key = 42\n").unwrap();

    let err = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent"))
        .expect_err("unknown keys should be rejected");
    assert!(matches!(err, crate::core::CrabError::Configuration { .. }));
}

#[test]
fn invalid_compression_string_returns_error() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(&p, "compression = \"brotli\"\n").unwrap();

    let err = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent"))
        .expect_err("invalid compression should fail");
    assert!(matches!(err, crate::core::CrabError::Configuration { .. }));
}

#[test]
fn parse_compression_variants() {
    assert_eq!(
        parse_compression("none", "t").unwrap(),
        CompressionConfig::None
    );
    assert_eq!(
        parse_compression("zstd", "t").unwrap(),
        CompressionConfig::Zstd { level: 3 }
    );
    assert_eq!(
        parse_compression("zstd(19)", "t").unwrap(),
        CompressionConfig::Zstd { level: 19 }
    );
    assert_eq!(
        parse_compression("lz4", "t").unwrap(),
        CompressionConfig::Lz4
    );
    assert!(parse_compression("brotli", "t").is_err());
    assert!(parse_compression("zstd(abc)", "t").is_err());
}

#[test]
fn compression_adaptive_defaults_to_true() {
    let cfg = Config::default();
    assert!(cfg.compression_adaptive);
}

#[test]
fn compression_adaptive_overlay_disables() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(&p, "compression_adaptive = false\n").unwrap();

    let cfg = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent"))
        .expect("should parse compression_adaptive");
    assert!(!cfg.compression_adaptive);
}

#[test]
fn compression_policy_adaptive_returns_adaptive() {
    let cfg = Config {
        compression_adaptive: true,
        ..Config::default()
    };
    // Adaptive policy should handle BG4 + entropy probing.
    // We verify it doesn't panic and returns a valid policy.
    let _policy = cfg.compression_policy();
}

#[test]
fn compression_policy_fixed_returns_fixed() {
    let cfg = Config {
        compression_adaptive: false,
        ..Config::default()
    };
    let _policy = cfg.compression_policy();
}

#[test]
fn operation_timeout_from_secs() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(&p, "operation_timeout_secs = 60\n").unwrap();

    let cfg = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent"))
        .expect("should parse timeout");
    assert_eq!(cfg.operation_timeout, Duration::from_secs(60));
}

#[test]
fn full_four_layer_precedence() {
    let dir = tempfile::tempdir().unwrap();

    let user = dir.path().join("user.toml");
    std::fs::write(
        &user,
        "max_retries = 10\nupload_concurrency = 16\ndownload_concurrency = 32\n",
    )
    .unwrap();

    let repo = dir.path().join("repo.toml");
    std::fs::write(&repo, "upload_concurrency = 2\n").unwrap();

    let local = Config::resolve_local_from(Some(user), repo).expect("should merge");
    assert_eq!(local.upload_concurrency, 2);
    assert_eq!(local.max_retries, 10);
    assert_eq!(local.download_concurrency, 32);
    assert_eq!(local.chunk_threshold_bytes, DEFAULT_CHUNK_THRESHOLD_BYTES);

    let final_cfg = local
        .resolve_remote(br#"{"max_retries":3,"chunk_threshold_bytes":999}"#)
        .expect("should merge remote");
    assert_eq!(final_cfg.max_retries, 3);
    assert_eq!(final_cfg.chunk_threshold_bytes, 999);
    assert_eq!(final_cfg.upload_concurrency, 2);
    assert_eq!(final_cfg.download_concurrency, 32);
}

// --- Version guard ---

#[test]
fn version_guard_passes_when_no_requirement() {
    let cfg = Config::default();
    assert!(cfg.required_cli_version.is_none());
    cfg.check_version_guard()
        .expect("no requirement should pass");
}

#[test]
fn version_guard_passes_when_binary_satisfies_requirement() {
    let mut cfg = Config::default();
    // Prereleases require an explicit comparator for that version; a
    // hardcoded stable lower bound does not accept a newer prerelease.
    let requirement = format!(">={}", Config::BINARY_VERSION);
    cfg.required_cli_version = Some(semver::VersionReq::parse(&requirement).unwrap());
    cfg.check_version_guard()
        .expect("declared version satisfies its inclusive lower bound");
}

#[test]
fn version_guard_stable_lower_bound_excludes_prereleases() {
    let current = semver::Version::parse(Config::BINARY_VERSION).unwrap();
    let mut cfg = Config::default();
    cfg.required_cli_version = Some(semver::VersionReq::parse(">=0.0.0").unwrap());
    assert_eq!(cfg.check_version_guard().is_ok(), current.pre.is_empty());
}

#[test]
fn version_guard_rejects_when_binary_too_old() {
    let mut cfg = Config::default();
    // Require a version higher than the current binary.
    cfg.required_cli_version = Some(semver::VersionReq::parse(">=99.0.0").unwrap());
    let err = cfg
        .check_version_guard()
        .expect_err("should reject old binary");
    assert!(
        matches!(err, crate::core::CrabError::IncompatibleFormat { .. }),
        "expected IncompatibleFormat, got: {err:?}"
    );
}

#[test]
fn version_guard_exact_match() {
    let mut cfg = Config::default();
    let current = Config::BINARY_VERSION;
    let req_str = format!("={current}");
    cfg.required_cli_version = Some(semver::VersionReq::parse(&req_str).unwrap());
    cfg.check_version_guard().expect("exact match should pass");
}

#[test]
fn overlay_remote_section() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(&p, "[remote]\nurl = \"crab://my-bucket/my-repo\"\n").unwrap();

    let cfg = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent"))
        .expect("should parse remote section");
    assert_eq!(cfg.remote_url.as_deref(), Some("crab://my-bucket/my-repo"));
}

#[test]
fn relocated_direct_clone_uses_only_a_local_setting_matching_origin() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    assert!(run_git(root, ["init", "-q"]).unwrap().status.success());
    let old = "crab://original/team/project";
    let new = "crab://restored/team/project";
    let tracked = format!("[remote]\nurl = \"{old}\"\n");
    std::fs::write(root.join("crab.toml"), &tracked).unwrap();
    std::fs::create_dir(root.join(".crab")).unwrap();
    std::fs::write(
        root.join(REPO_CONFIG_REL),
        format!("[remote]\nurl = \"{new}\"\n"),
    )
    .unwrap();
    for (origin, expected) in [
        (new, new),
        ("https://example.test/team/project.git", old),
        (old, old),
    ] {
        assert!(
            run_git(root, ["config", "remote.origin.url", origin])
                .unwrap()
                .status
                .success()
        );
        let config = Config::resolve_for_repo(root).unwrap();
        assert_eq!(config.remote_url.as_deref(), Some(expected));
        assert_eq!(
            crate::core::project_config::ProjectConfig::remote_url(root).unwrap(),
            expected
        );
        assert_eq!(
            Config::sdk_worktree_content_source(root)
                .unwrap()
                .as_deref(),
            Some(expected)
        );
    }
    assert_eq!(
        std::fs::read_to_string(root.join("crab.toml")).unwrap(),
        tracked
    );
}

#[test]
fn resolve_for_repo_uses_shared_config_for_no_checkout_linked_worktree() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    let linked = dir.path().join("linked");

    let init = std::process::Command::new("git")
        .args(["init", "-q", repo.to_str().unwrap()])
        .output();
    if init.is_err() || !init.unwrap().status.success() {
        eprintln!("SKIP: git unavailable or fixture setup failed");
        return;
    }
    run_git(&repo, ["config", "user.email", "worktree@crab.dev"]);
    run_git(&repo, ["config", "user.name", "crab-worktree"]);
    std::fs::write(repo.join("README.md"), b"initial\n").unwrap();
    run_git(&repo, ["add", "README.md"]);
    let commit = run_git(&repo, ["commit", "-qm", "init"]);
    if commit.is_none_or(|output| !output.status.success()) {
        eprintln!("SKIP: git commit failed");
        return;
    }

    std::fs::create_dir_all(repo.join(".crab")).unwrap();
    std::fs::write(
        repo.join(".crab").join("local.toml"),
        "[remote]\nurl = \"crab://bucket/shared-config\"\n",
    )
    .unwrap();

    let add = run_git(
        &repo,
        [
            "worktree",
            "add",
            "-q",
            "--detach",
            "--no-checkout",
            linked.to_str().unwrap(),
            "HEAD",
        ],
    );
    if add.is_none_or(|output| !output.status.success()) {
        eprintln!("SKIP: git worktree add --no-checkout failed");
        return;
    }

    assert!(!linked.join("crab.toml").exists());
    let cfg = Config::resolve_for_repo(&linked).expect("linked config");
    assert_eq!(
        cfg.remote_url.as_deref(),
        Some("crab://bucket/shared-config")
    );
}

#[test]
fn format_upgrade_requires_a_direct_unreplicated_origin() {
    let mut config = Config::default();
    config.check_format_upgrade_authority().unwrap();
    config.replication = Some(ReplicationConfig::default());
    assert!(matches!(
        config.check_format_upgrade_authority(),
        Err(CrabError::Configuration { key, .. }) if key == "upgrade-format"
    ));
    config.replication = None;
    config.auth.provider = AuthProvider::CrabAuth;
    assert!(matches!(
        config.check_format_upgrade_authority(),
        Err(CrabError::Configuration { key, .. }) if key == "upgrade-format"
    ));
}

#[test]
fn project_config_replication_augments_local_config() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    let git_dir = repo.join(".git");
    std::fs::create_dir_all(&git_dir).unwrap();
    let git_config = git_dir.join("config");
    std::fs::write(&git_config, "").unwrap();
    std::fs::write(
        repo.join("crab.toml"),
        r#"[remote]
url = "crab://primary-bucket/org/repo"

[replication]
primary = "crab://primary-bucket/org/repo"

[[replication.replicas]]
name = "west"
provider = "s3"
url = "s3://replica-bucket/org/repo"
region = "us-west-2"
"#,
    )
    .unwrap();

    let cfg = Config::resolve_local_from(None, git_config)
        .expect("should merge project replication config");
    assert_eq!(
        cfg.remote_url.as_deref(),
        Some("crab://primary-bucket/org/repo")
    );
    let replication = cfg.replication.expect("replication config");
    assert_eq!(
        replication.primary.as_deref(),
        Some("crab://primary-bucket/org/repo")
    );
    assert_eq!(replication.replicas[0].name, "west");
}

#[test]
fn project_config_auth_storage_provider_augments_local_config() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    let git_dir = repo.join(".git");
    std::fs::create_dir_all(&git_dir).unwrap();
    let git_config = git_dir.join("config");
    std::fs::write(&git_config, "").unwrap();
    std::fs::write(
        repo.join("crab.toml"),
        r#"[remote]
url = "crab://gcs-bucket/org/repo"

[auth]
storage_provider = "gcs"
"#,
    )
    .unwrap();

    let cfg = Config::resolve_local_from(None, git_config)
        .expect("should merge project auth storage provider");
    assert_eq!(cfg.auth.storage_provider, StorageProvider::Gcs);
}

#[test]
fn overlay_perf_persist_and_path() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(&p, "[perf]\npersist = false\npath = \"/tmp/perf.json\"\n").unwrap();

    let cfg = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent"))
        .expect("should parse perf persist/path");
    assert!(!cfg.perf_persist);
    assert_eq!(cfg.perf_path, "/tmp/perf.json");
}

#[test]
fn staging_alias_segment_target_size() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(
        &p,
        "[staging]\nsegment_target_size = 67108864\ncompaction_dead_ratio = 0.3\n",
    )
    .unwrap();

    let cfg = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent"))
        .expect("should parse staging aliases");
    assert_eq!(cfg.staging.segment_target_bytes, 67_108_864);
    assert!((cfg.staging.compact_dead_ratio - 0.3).abs() < f64::EPSILON);
}

#[test]
fn lz4_compression_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(&p, "compression = \"lz4\"\n").unwrap();

    let cfg = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent"))
        .expect("should parse lz4 compression");
    assert_eq!(cfg.compression, CompressionConfig::Lz4);
}

#[test]
fn cache_budget_overlays_distinguish_inheritance_unlimited_and_zero() {
    let mut config = Config::default();
    assert_eq!(config.cache.max_bytes, None);
    for (overlay, expected) in [
        ("max_bytes = 1024", Some(1024)),
        ("", Some(1024)),
        ("max_bytes = \"unlimited\"", None),
        ("max_bytes = 0", Some(0)),
    ] {
        config.apply_cache_overlay(toml::from_str(overlay).unwrap());
        assert_eq!(config.cache.max_bytes, expected, "{overlay}");
        assert_eq!(
            crab_cache_store::CacheConfig::from(&config.cache).max_bytes,
            expected
        );
    }
    for invalid in [
        "max_bytes = -1",
        "max_bytes = \"invalid\"",
        "max_bytes = true",
    ] {
        assert!(
            toml::from_str::<CacheOverlay>(invalid).is_err(),
            "{invalid}"
        );
    }
}

#[test]
fn overlay_cache_max_bytes_sets_product_budget() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(&p, "[cache]\nmax_bytes = 536870912\n").unwrap();

    let cfg = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent"))
        .expect("should parse cache.max_bytes");
    assert_eq!(cfg.cache.max_bytes, Some(536_870_912));
}

#[test]
fn tagged_cache_settings_remain_compatible() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.toml");
    std::fs::write(
        &config_path,
        "chunk_cache_bytes = 1024\nshard_cache_bytes = 2048\n[cache]\nchunk_cache_dir = 'ranges'\n",
    )
    .unwrap();
    let config =
        Config::resolve_local_from(Some(config_path), PathBuf::from("/nonexistent")).unwrap();
    assert_eq!(config.effective_chunk_cache_dir(), Path::new("ranges"));
    assert_eq!(config.effective_chunk_cache_max_bytes(), Some(1024));
    assert_eq!(config.effective_shard_cache_max_bytes(), Some(2048));
}

#[test]
fn canonical_cache_budget_overrides_tagged_settings() {
    let mut config = Config::default();
    let overlay = toml::from_str(
        "chunk_cache_bytes = 1024\nshard_cache_bytes = 2048\n[cache]\nmax_bytes = 'unlimited'\n",
    )
    .unwrap();
    config.apply_overlay(overlay, "test".into()).unwrap();
    assert_eq!(config.effective_chunk_cache_max_bytes(), None);
    assert_eq!(config.effective_shard_cache_max_bytes(), None);
}

#[test]
fn overlay_cache_rejects_unknown_settings() {
    for input in ["[cache]\nmax_size = 1024\n", "[cache]\nmax_byte = 1024\n"] {
        let error = toml::from_str::<ConfigOverlay>(input)
            .expect_err("cache policy must not accept ineffective settings");
        assert!(
            error.to_string().contains("unknown field"),
            "{input}: {error}"
        );
    }
}

#[test]
fn effective_chunk_cache_dir_defaults_to_cache_root_chunks() {
    let cfg = Config::default();
    let dir = cfg.effective_chunk_cache_dir();
    assert!(
        dir.ends_with("chunks"),
        "expected default dir to end in 'chunks', got {dir:?}"
    );
}

#[test]
fn overlay_shard_chunk_index_table_max_size() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(&p, "[shard]\nchunk_index_table_max_size = 134217728\n").unwrap();

    let cfg = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent"))
        .expect("should parse shard.chunk_index_table_max_size");
    assert_eq!(cfg.shard_chunk_index_table_max_size, 128 * 1024 * 1024);
}

// --- Auth config parsing ---

#[test]
fn auth_config_defaults_to_static_auto() {
    let cfg = Config::default();
    assert_eq!(cfg.auth.provider, AuthProvider::Static);
    assert_eq!(cfg.auth.storage_provider, StorageProvider::Auto);
    assert!(cfg.auth.issuer_url.is_none());
    assert!(cfg.auth.client_id.is_none());
    assert!(cfg.auth.auth_endpoint.is_none());
    assert_eq!(cfg.auth.scopes, "openid email profile");
    assert_eq!(cfg.auth.token_cache_path, "~/.config/crab/tokens/");
    assert!(cfg.auth.aws.role_arn.is_none());
    assert!(cfg.auth.aws.region.is_none());
    assert_eq!(cfg.auth.aws.session_duration_secs, 3600);
    assert!(cfg.auth.gcp.workload_identity_pool.is_none());
    assert!(cfg.auth.azure.tenant_id.is_none());
}

#[test]
fn auth_overlay_parses_all_provider_variants() {
    let variants = [
        ("aws-oidc", AuthProvider::AwsOidc),
        ("gcp-workload-identity", AuthProvider::GcpWorkloadIdentity),
        ("azure-entra", AuthProvider::AzureEntra),
        ("crab-auth", AuthProvider::CrabAuth),
        ("static", AuthProvider::Static),
        ("none", AuthProvider::None),
    ];
    for (toml_val, expected) in variants {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("config.toml");
        std::fs::write(&p, format!("[auth]\nprovider = \"{toml_val}\"\n")).unwrap();

        let cfg = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent"))
            .unwrap_or_else(|e| panic!("provider '{toml_val}' should parse: {e:?}"));
        assert_eq!(cfg.auth.provider, expected, "mismatch for '{toml_val}'");
    }
}

#[test]
fn auth_overlay_parses_all_storage_provider_variants() {
    let variants = [
        ("s3", StorageProvider::S3),
        ("gcs", StorageProvider::Gcs),
        ("azure", StorageProvider::Azure),
        ("auto", StorageProvider::Auto),
    ];
    for (toml_val, expected) in variants {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("config.toml");
        std::fs::write(&p, format!("[auth]\nstorage_provider = \"{toml_val}\"\n")).unwrap();

        let cfg = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent"))
            .unwrap_or_else(|e| panic!("storage_provider '{toml_val}' should parse: {e:?}"));
        assert_eq!(
            cfg.auth.storage_provider, expected,
            "mismatch for '{toml_val}'"
        );
    }
}

#[test]
fn storage_provider_maps_to_concrete_provider_kind() {
    assert_eq!(
        StorageProvider::parse_config_value("s3"),
        Some(StorageProvider::S3)
    );
    assert_eq!(
        StorageProvider::parse_config_value("gcs"),
        Some(StorageProvider::Gcs)
    );
    assert_eq!(
        StorageProvider::parse_config_value("azure"),
        Some(StorageProvider::Azure)
    );
    assert_eq!(
        StorageProvider::parse_config_value("auto"),
        Some(StorageProvider::Auto)
    );
    assert_eq!(StorageProvider::parse_config_value("local"), None);

    assert_eq!(StorageProvider::S3.toml_value(), "s3");
    assert_eq!(StorageProvider::Gcs.toml_value(), "gcs");
    assert_eq!(StorageProvider::Azure.toml_value(), "azure");
    assert_eq!(StorageProvider::Auto.toml_value(), "auto");

    assert_eq!(
        StorageProvider::S3.label(),
        "s3 (Amazon S3 or S3-compatible)"
    );
    assert_eq!(StorageProvider::Gcs.label(), "gcs (Google Cloud Storage)");
    assert_eq!(StorageProvider::Azure.label(), "azure (Azure Blob Storage)");
    assert_eq!(
        StorageProvider::Auto.label(),
        "auto (CRAB_STORAGE_PROVIDER or s3)"
    );

    assert_eq!(StorageProvider::S3.credential_discovery_scheme(), None);
    assert_eq!(
        StorageProvider::Gcs.credential_discovery_scheme(),
        Some("gs")
    );
    assert_eq!(
        StorageProvider::Azure.credential_discovery_scheme(),
        Some("az")
    );
    assert_eq!(StorageProvider::Auto.credential_discovery_scheme(), None);

    assert_eq!(
        StorageProvider::S3.storage_provider_kind(),
        Some(StorageProviderKind::S3)
    );
    assert_eq!(
        StorageProvider::Gcs.storage_provider_kind(),
        Some(StorageProviderKind::Gcs)
    );
    assert_eq!(
        StorageProvider::Azure.storage_provider_kind(),
        Some(StorageProviderKind::Azure)
    );
    assert_eq!(StorageProvider::Auto.storage_provider_kind(), None);

    assert_eq!(
        StorageProvider::from_storage_provider_kind(StorageProviderKind::S3),
        Some(StorageProvider::S3)
    );
    assert_eq!(
        StorageProvider::from_storage_provider_kind(StorageProviderKind::Gcs),
        Some(StorageProvider::Gcs)
    );
    assert_eq!(
        StorageProvider::from_storage_provider_kind(StorageProviderKind::Azure),
        Some(StorageProvider::Azure)
    );
    assert_eq!(
        StorageProvider::from_storage_provider_kind(StorageProviderKind::Local),
        None
    );
}

#[test]
fn auth_overlay_invalid_provider_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(&p, "[auth]\nprovider = \"bogus-provider\"\n").unwrap();

    let err = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent"))
        .expect_err("invalid provider should be rejected");
    assert!(matches!(err, crate::core::CrabError::Configuration { .. }));
}

#[test]
fn auth_overlay_missing_optional_fields_use_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    // Only set provider — everything else should keep defaults.
    std::fs::write(&p, "[auth]\nprovider = \"aws-oidc\"\n").unwrap();

    let cfg = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent"))
        .expect("should parse with missing optional fields");
    assert_eq!(cfg.auth.provider, AuthProvider::AwsOidc);
    assert_eq!(cfg.auth.storage_provider, StorageProvider::Auto);
    assert!(cfg.auth.issuer_url.is_none());
    assert!(cfg.auth.client_id.is_none());
    assert_eq!(cfg.auth.scopes, "openid email profile");
    assert_eq!(cfg.auth.aws.session_duration_secs, 3600);
}

#[test]
fn auth_overlay_selects_local_aws_profile() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "[auth]\naws_profile = \"ml-team\"\n").unwrap();
    let overlay = read_toml_overlay(&path).unwrap();
    let mut config = Config::default();

    config
        .apply_overlay(overlay, path.display().to_string())
        .unwrap();

    assert_eq!(config.auth.aws.profile.as_deref(), Some("ml-team"));
}

#[test]
fn auth_overlay_full_aws_oidc_config() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(
        &p,
        r#"[auth]
provider = "aws-oidc"
issuer_url = "https://login.corp.example.com"
client_id = "crab-cli-prod"
scopes = "openid email"
token_cache_path = "/tmp/tokens"

[auth.aws]
role_arn = "arn:aws:iam::123456789012:role/crab-dev"
region = "us-west-2"
session_duration_secs = 7200
"#,
    )
    .unwrap();

    let cfg = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent"))
        .expect("should parse full AWS OIDC config");
    assert_eq!(cfg.auth.provider, AuthProvider::AwsOidc);
    assert_eq!(
        cfg.auth.issuer_url.as_deref(),
        Some("https://login.corp.example.com")
    );
    assert_eq!(cfg.auth.client_id.as_deref(), Some("crab-cli-prod"));
    assert_eq!(cfg.auth.scopes, "openid email");
    assert_eq!(cfg.auth.token_cache_path, "/tmp/tokens");
    assert_eq!(
        cfg.auth.aws.role_arn.as_deref(),
        Some("arn:aws:iam::123456789012:role/crab-dev")
    );
    assert_eq!(cfg.auth.aws.region.as_deref(), Some("us-west-2"));
    assert_eq!(cfg.auth.aws.session_duration_secs, 7200);
}

#[test]
fn auth_overlay_full_gcp_config() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(
        &p,
        r#"[auth]
provider = "gcp-workload-identity"
issuer_url = "https://login.corp.example.com"
client_id = "crab-cli"

[auth.gcp]
workload_identity_pool = "projects/123/locations/global/workloadIdentityPools/pool/providers/idp"
service_account = "crab@proj.iam.gserviceaccount.com"
project_id = "my-project"
"#,
    )
    .unwrap();

    let cfg = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent"))
        .expect("should parse full GCP config");
    assert_eq!(cfg.auth.provider, AuthProvider::GcpWorkloadIdentity);
    assert!(cfg.auth.gcp.workload_identity_pool.is_some());
    assert_eq!(
        cfg.auth.gcp.service_account.as_deref(),
        Some("crab@proj.iam.gserviceaccount.com")
    );
    assert_eq!(cfg.auth.gcp.project_id.as_deref(), Some("my-project"));
}

#[test]
fn auth_overlay_full_azure_config() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(
        &p,
        r#"[auth]
provider = "azure-entra"
issuer_url = "https://login.microsoftonline.com/tenant/v2.0"
client_id = "app-id"

[auth.azure]
tenant_id = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"
subscription_id = "sub-123"
storage_account = "mlmodels"
"#,
    )
    .unwrap();

    let cfg = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent"))
        .expect("should parse full Azure config");
    assert_eq!(cfg.auth.provider, AuthProvider::AzureEntra);
    assert_eq!(
        cfg.auth.azure.tenant_id.as_deref(),
        Some("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee")
    );
    assert_eq!(cfg.auth.azure.subscription_id.as_deref(), Some("sub-123"));
    assert_eq!(cfg.auth.azure.storage_account.as_deref(), Some("mlmodels"));
}

#[test]
fn auth_overlay_crab_auth_canonical_config() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(
        &p,
        r#"[auth]
provider = "crab-auth"
issuer_url = "https://login.corp.example.com"
client_id = "crab-cli"
auth_endpoint = "https://crab-auth.corp.example.com/v1/credentials"
"#,
    )
    .unwrap();

    let cfg = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent"))
        .expect("should parse crab-auth config");
    assert_eq!(cfg.auth.provider, AuthProvider::CrabAuth);
    assert_eq!(cfg.auth.provider.as_str(), "crab-auth");
    assert_eq!(
        cfg.auth.auth_endpoint.as_deref(),
        Some("https://crab-auth.corp.example.com/v1/credentials")
    );
}

#[test]
fn aws_session_duration_clamped_to_valid_range() {
    // Below minimum (900)
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(
        &p,
        "[auth]\nprovider = \"aws-oidc\"\n\n[auth.aws]\nsession_duration_secs = 100\n",
    )
    .unwrap();

    let cfg = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent"))
        .expect("should parse and clamp low duration");
    assert_eq!(cfg.auth.aws.session_duration_secs, 900);

    // Above maximum (43200)
    let p2 = dir.path().join("config2.toml");
    std::fs::write(
        &p2,
        "[auth]\nprovider = \"aws-oidc\"\n\n[auth.aws]\nsession_duration_secs = 99999\n",
    )
    .unwrap();

    let cfg2 = Config::resolve_local_from(Some(p2), PathBuf::from("/nonexistent"))
        .expect("should parse and clamp high duration");
    assert_eq!(cfg2.auth.aws.session_duration_secs, 43200);

    // Within range — no clamping
    let p3 = dir.path().join("config3.toml");
    std::fs::write(
        &p3,
        "[auth]\nprovider = \"aws-oidc\"\n\n[auth.aws]\nsession_duration_secs = 7200\n",
    )
    .unwrap();

    let cfg3 = Config::resolve_local_from(Some(p3), PathBuf::from("/nonexistent"))
        .expect("should parse valid duration without clamping");
    assert_eq!(cfg3.auth.aws.session_duration_secs, 7200);
}

#[test]
fn auth_overlay_merges_across_layers() {
    let dir = tempfile::tempdir().unwrap();

    // User TOML: sets provider, issuer_url, client_id, aws role
    let user = dir.path().join("user.toml");
    std::fs::write(
        &user,
        r#"[auth]
provider = "aws-oidc"
issuer_url = "https://login.corp.example.com"
client_id = "crab-cli"
scopes = "openid email"

[auth.aws]
role_arn = "arn:aws:iam::111111111111:role/user-role"
region = "us-east-1"
session_duration_secs = 3600
"#,
    )
    .unwrap();

    // Repo TOML: overrides region and session duration
    let repo = dir.path().join("repo.toml");
    std::fs::write(
        &repo,
        r#"[auth.aws]
region = "eu-west-1"
session_duration_secs = 7200
"#,
    )
    .unwrap();

    let local = Config::resolve_local_from(Some(user), repo).expect("should merge user + repo");

    // Provider, issuer, client_id from user layer
    assert_eq!(local.auth.provider, AuthProvider::AwsOidc);
    assert_eq!(
        local.auth.issuer_url.as_deref(),
        Some("https://login.corp.example.com")
    );
    assert_eq!(local.auth.client_id.as_deref(), Some("crab-cli"));
    assert_eq!(local.auth.scopes, "openid email");
    // role_arn from user layer (repo didn't override)
    assert_eq!(
        local.auth.aws.role_arn.as_deref(),
        Some("arn:aws:iam::111111111111:role/user-role")
    );
    // region and session_duration overridden by repo layer
    assert_eq!(local.auth.aws.region.as_deref(), Some("eu-west-1"));
    assert_eq!(local.auth.aws.session_duration_secs, 7200);

    // Remote JSON layer: override provider to crab-auth, add endpoint
    let remote_json = br#"{
            "auth": {
                "provider": "crab-auth",
                "auth_endpoint": "https://crab-auth.corp.example.com/v1/creds"
            }
        }"#;
    let final_cfg = local
        .resolve_remote(remote_json)
        .expect("should merge remote JSON");

    // Remote overrode provider
    assert_eq!(final_cfg.auth.provider, AuthProvider::CrabAuth);
    assert_eq!(
        final_cfg.auth.auth_endpoint.as_deref(),
        Some("https://crab-auth.corp.example.com/v1/creds")
    );
    // Earlier layers preserved for non-overridden fields
    assert_eq!(
        final_cfg.auth.issuer_url.as_deref(),
        Some("https://login.corp.example.com")
    );
    assert_eq!(final_cfg.auth.aws.region.as_deref(), Some("eu-west-1"));
}

// --- Tier config ---

#[test]
fn tier_config_defaults() {
    let cfg = TierConfig::default();
    assert!(!cfg.enabled);
    assert_eq!(cfg.to_ia_days, 30);
    assert_eq!(cfg.to_deep_days, 180);
    assert_eq!(cfg.noncurrent_days, 30);
    assert_eq!(cfg.restore_tier, "standard");
    assert_eq!(cfg.restore_duration_days, 7);
    assert_eq!(cfg.restore_max_concurrency, 16);
    assert_eq!(cfg.restore_timeout_secs, 21600);
    assert_eq!(cfg.optimize_xorbs_output_class, "standard");
}

#[test]
fn config_default_embeds_tier_defaults() {
    let cfg = Config::default();
    assert!(!cfg.tier.enabled);
    assert_eq!(cfg.tier.to_ia_days, 30);
    assert_eq!(cfg.tier.restore_tier, "standard");
}

#[test]
fn overlay_tier_section_parses_all_fields() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(
        &p,
        r#"[tier]
enabled = true
to_ia_days = 60
to_deep_days = 365
noncurrent_days = 90
restore_tier = "expedited"
restore_duration_days = 14
restore_max_concurrency = 32
restore_timeout_secs = 43200
optimize_xorbs_output_class = "standard-ia"
"#,
    )
    .unwrap();

    let cfg = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent"))
        .expect("should parse tier section");
    assert!(cfg.tier.enabled);
    assert_eq!(cfg.tier.to_ia_days, 60);
    assert_eq!(cfg.tier.to_deep_days, 365);
    assert_eq!(cfg.tier.noncurrent_days, 90);
    assert_eq!(cfg.tier.restore_tier, "expedited");
    assert_eq!(cfg.tier.restore_duration_days, 14);
    assert_eq!(cfg.tier.restore_max_concurrency, 32);
    assert_eq!(cfg.tier.restore_timeout_secs, 43200);
    assert_eq!(cfg.tier.optimize_xorbs_output_class, "standard-ia");
}

#[test]
fn overlay_tier_partial_preserves_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(&p, "[tier]\nenabled = true\n").unwrap();

    let _guard = STORAGE_ECONOMY_ENV_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    clear_storage_economy_env();
    let cfg = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent"))
        .expect("should parse partial tier section");
    assert!(cfg.tier.enabled);
    assert_eq!(cfg.tier.to_ia_days, 30);
    assert_eq!(cfg.tier.restore_tier, "standard");
}

// --- Cost config ---

#[test]
fn cost_config_defaults() {
    let cfg = CostConfig::default();
    assert_eq!(cfg.inventory_source, "auto");
    assert_eq!(cfg.list_concurrency, 32);
    assert!((cfg.sample_ratio - 1.0).abs() < f64::EPSILON);
    assert!(cfg.pricing_file.is_empty());
    assert!(cfg.price_table_version.is_empty());
    assert_eq!(cfg.access_window_days, 90);
    assert!(!cfg.apply_free_tier);
    assert_eq!(cfg.report_max_staleness_hours, 48);
}

#[test]
fn config_default_embeds_cost_defaults() {
    let cfg = Config::default();
    assert_eq!(cfg.cost.inventory_source, "auto");
    assert_eq!(cfg.cost.list_concurrency, 32);
}

#[test]
fn overlay_cost_section_parses_all_fields() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(
        &p,
        r#"[cost]
inventory_source = "live"
list_concurrency = 64
sample_ratio = 0.5
pricing_file = "/etc/crab/prices.yaml"
price_table_version = "2026-03-01"
access_window_days = 180
apply_free_tier = true
report_max_staleness_hours = 24
"#,
    )
    .unwrap();

    let cfg = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent"))
        .expect("should parse cost section");
    assert_eq!(cfg.cost.inventory_source, "live");
    assert_eq!(cfg.cost.list_concurrency, 64);
    assert!((cfg.cost.sample_ratio - 0.5).abs() < f64::EPSILON);
    assert_eq!(cfg.cost.pricing_file, "/etc/crab/prices.yaml");
    assert_eq!(cfg.cost.price_table_version, "2026-03-01");
    assert_eq!(cfg.cost.access_window_days, 180);
    assert!(cfg.cost.apply_free_tier);
    assert_eq!(cfg.cost.report_max_staleness_hours, 24);
}

#[test]
fn overlay_cost_partial_preserves_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(&p, "[cost]\ninventory_source = \"report\"\n").unwrap();

    let _guard = STORAGE_ECONOMY_ENV_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    clear_storage_economy_env();
    let cfg = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent"))
        .expect("should parse partial cost section");
    assert_eq!(cfg.cost.inventory_source, "report");
    assert_eq!(cfg.cost.list_concurrency, 32);
    assert!((cfg.cost.sample_ratio - 1.0).abs() < f64::EPSILON);
}

// --- Optimize xorb config ---

#[test]
fn optimize_xorbs_config_defaults() {
    let cfg = OptimizeXorbsConfig::default();
    assert!(cfg.profiles.is_empty());
}

#[test]
fn config_default_embeds_optimize_xorbs_defaults() {
    let cfg = Config::default();
    assert!(cfg.optimize.xorbs.profiles.is_empty());
}

#[test]
fn overlay_optimize_xorbs_section_parses_profiles() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(
        &p,
        r#"[optimize.xorbs.profiles.ml]
target_xorb_bytes = 268435456
max_xorbs_per_file = 4
group_by = "file"
compression = "zstd:3"

[optimize.xorbs.profiles.code]
target_xorb_bytes = 16777216
"#,
    )
    .unwrap();

    let cfg = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent"))
        .expect("should parse optimize_xorbs profiles");
    assert_eq!(cfg.optimize.xorbs.profiles.len(), 2);

    let ml = cfg.optimize.xorbs.profiles.get("ml").expect("ml profile");
    assert_eq!(ml.target_xorb_bytes, Some(268_435_456));
    assert_eq!(ml.max_xorbs_per_file, Some(4));
    assert_eq!(ml.group_by.as_deref(), Some("file"));
    assert_eq!(ml.compression.as_deref(), Some("zstd:3"));

    let code = cfg
        .optimize
        .xorbs
        .profiles
        .get("code")
        .expect("code profile");
    assert_eq!(code.target_xorb_bytes, Some(16_777_216));
    assert!(code.max_xorbs_per_file.is_none());
}

#[test]
fn legacy_xorb_profile_section_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        "[restripe.profiles.custom]\ntarget_xorb_bytes = 134217728\n",
    )
    .unwrap();

    let error = Config::resolve_local_from(Some(path), PathBuf::from("/nonexistent"))
        .expect_err("legacy xorb profile section must be rejected");
    assert!(error.to_string().contains("restripe"));
}

// --- GC config ---

#[test]
fn gc_config_defaults() {
    let cfg = GcConfig::default();
    assert!(!cfg.class_aware);
}

#[test]
fn config_default_embeds_gc_defaults() {
    let cfg = Config::default();
    assert!(!cfg.gc.class_aware);
    assert_eq!(cfg.gc.list_profile, GcListProfile::Adaptive);
}

#[test]
fn overlay_gc_section_parses_class_aware() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(&p, "[gc]\nclass_aware = true\n").unwrap();

    let cfg = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent"))
        .expect("should parse gc section");
    assert!(cfg.gc.class_aware);
}

#[test]
fn overlay_gc_section_parses_list_profile() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(&p, "[gc]\nlist_profile = \"cost\"\n").unwrap();

    let cfg = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent"))
        .expect("should parse gc list profile");

    assert_eq!(cfg.gc.list_profile, GcListProfile::Cost);
}

// --- Hydrate auto_restore ---

#[test]
fn hydrate_auto_restore_defaults_to_true() {
    let cfg = Config::default();
    assert!(cfg.hydrate.auto_restore);
}

#[test]
fn overlay_hydrate_auto_restore() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(&p, "[hydrate]\nauto_restore = false\n").unwrap();

    let cfg = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent"))
        .expect("should parse hydrate.auto_restore");
    assert!(!cfg.hydrate.auto_restore);
}

// --- Hydrate auto_prefetch ---

#[test]
fn hydrate_auto_prefetch_defaults_to_true() {
    let cfg = Config::default();
    assert!(cfg.hydrate.auto_prefetch);
}

#[test]
fn overlay_hydrate_auto_prefetch_false() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(&p, "[hydrate]\nauto_prefetch = false\n").unwrap();

    let cfg = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent"))
        .expect("should parse hydrate.auto_prefetch");
    assert!(!cfg.hydrate.auto_prefetch);
}

#[test]
fn overlay_hydrate_auto_prefetch_explicit_true() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(&p, "[hydrate]\nauto_prefetch = true\n").unwrap();

    let cfg = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent"))
        .expect("should parse hydrate.auto_prefetch = true");
    assert!(cfg.hydrate.auto_prefetch);
}

// --- Tier/Cost/GC env overrides ---

/// Env vars used by tier/cost/gc tests.
const STORAGE_ECONOMY_ENV_VARS: &[&str] = &[
    "CRAB_TIER_ENABLED",
    "CRAB_TIER_TO_IA_DAYS",
    "CRAB_TIER_TO_DEEP_DAYS",
    "CRAB_TIER_NONCURRENT_DAYS",
    "CRAB_TIER_RESTORE_TIER",
    "CRAB_TIER_RESTORE_DURATION_DAYS",
    "CRAB_TIER_RESTORE_MAX_CONCURRENCY",
    "CRAB_TIER_RESTORE_TIMEOUT_SECS",
    "CRAB_TIER_OPTIMIZE_XORBS_OUTPUT_CLASS",
    "CRAB_COST_INVENTORY_SOURCE",
    "CRAB_COST_LIST_CONCURRENCY",
    "CRAB_COST_SAMPLE_RATIO",
    "CRAB_COST_PRICING_FILE",
    "CRAB_COST_PRICE_TABLE_VERSION",
    "CRAB_COST_ACCESS_WINDOW_DAYS",
    "CRAB_COST_APPLY_FREE_TIER",
    "CRAB_COST_REPORT_MAX_STALENESS_HOURS",
    "CRAB_GC_CLASS_AWARE",
];

fn clear_storage_economy_env() {
    for var in STORAGE_ECONOMY_ENV_VARS {
        // SAFETY: tests run in a shared process but never in parallel for
        // the same env var — the mutex below serializes access.
        unsafe {
            std::env::remove_var(var);
        }
    }
}

static STORAGE_ECONOMY_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn tier_env_overrides_apply() {
    let _guard = STORAGE_ECONOMY_ENV_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    clear_storage_economy_env();
    // SAFETY: env mutations serialized by STORAGE_ECONOMY_ENV_LOCK.
    unsafe {
        std::env::set_var("CRAB_TIER_ENABLED", "true");
        std::env::set_var("CRAB_TIER_TO_IA_DAYS", "60");
        std::env::set_var("CRAB_TIER_TO_DEEP_DAYS", "365");
        std::env::set_var("CRAB_TIER_NONCURRENT_DAYS", "90");
        std::env::set_var("CRAB_TIER_RESTORE_TIER", "expedited");
        std::env::set_var("CRAB_TIER_RESTORE_DURATION_DAYS", "14");
        std::env::set_var("CRAB_TIER_RESTORE_MAX_CONCURRENCY", "32");
        std::env::set_var("CRAB_TIER_RESTORE_TIMEOUT_SECS", "43200");
        std::env::set_var("CRAB_TIER_OPTIMIZE_XORBS_OUTPUT_CLASS", "standard-ia");
    }

    let mut cfg = TierConfig::default();
    cfg.apply_env_overrides();

    assert!(cfg.enabled);
    assert_eq!(cfg.to_ia_days, 60);
    assert_eq!(cfg.to_deep_days, 365);
    assert_eq!(cfg.noncurrent_days, 90);
    assert_eq!(cfg.restore_tier, "expedited");
    assert_eq!(cfg.restore_duration_days, 14);
    assert_eq!(cfg.restore_max_concurrency, 32);
    assert_eq!(cfg.restore_timeout_secs, 43200);
    assert_eq!(cfg.optimize_xorbs_output_class, "standard-ia");

    clear_storage_economy_env();
}

#[test]
fn cost_env_overrides_apply() {
    let _guard = STORAGE_ECONOMY_ENV_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    clear_storage_economy_env();
    // SAFETY: env mutations serialized by STORAGE_ECONOMY_ENV_LOCK.
    unsafe {
        std::env::set_var("CRAB_COST_INVENTORY_SOURCE", "live");
        std::env::set_var("CRAB_COST_LIST_CONCURRENCY", "64");
        std::env::set_var("CRAB_COST_SAMPLE_RATIO", "0.25");
        std::env::set_var("CRAB_COST_PRICING_FILE", "/tmp/prices.yaml");
        std::env::set_var("CRAB_COST_PRICE_TABLE_VERSION", "2026-06-01");
        std::env::set_var("CRAB_COST_ACCESS_WINDOW_DAYS", "180");
        std::env::set_var("CRAB_COST_APPLY_FREE_TIER", "true");
        std::env::set_var("CRAB_COST_REPORT_MAX_STALENESS_HOURS", "12");
    }

    let mut cfg = CostConfig::default();
    cfg.apply_env_overrides();

    assert_eq!(cfg.inventory_source, "live");
    assert_eq!(cfg.list_concurrency, 64);
    assert!((cfg.sample_ratio - 0.25).abs() < f64::EPSILON);
    assert_eq!(cfg.pricing_file, "/tmp/prices.yaml");
    assert_eq!(cfg.price_table_version, "2026-06-01");
    assert_eq!(cfg.access_window_days, 180);
    assert!(cfg.apply_free_tier);
    assert_eq!(cfg.report_max_staleness_hours, 12);

    clear_storage_economy_env();
}

#[test]
fn gc_env_overrides_apply() {
    let _guard = STORAGE_ECONOMY_ENV_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    clear_storage_economy_env();
    // SAFETY: env mutations serialized by STORAGE_ECONOMY_ENV_LOCK.
    unsafe {
        std::env::set_var("CRAB_GC_CLASS_AWARE", "true");
    }

    let mut cfg = GcConfig::default();
    cfg.apply_env_overrides();

    assert!(cfg.class_aware);

    clear_storage_economy_env();
}

#[test]
fn tier_env_overrides_precedence_over_toml() {
    let _guard = STORAGE_ECONOMY_ENV_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    clear_storage_economy_env();

    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(
        &p,
        "[tier]\nenabled = false\nto_ia_days = 60\nrestore_tier = \"bulk\"\n",
    )
    .unwrap();

    // Env overrides TOML for enabled and restore_tier.
    // SAFETY: env mutations serialized by STORAGE_ECONOMY_ENV_LOCK.
    unsafe {
        std::env::set_var("CRAB_TIER_ENABLED", "true");
        std::env::set_var("CRAB_TIER_RESTORE_TIER", "expedited");
    }

    let cfg = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent"))
        .expect("should parse with env overrides");

    // Env wins over TOML.
    assert!(cfg.tier.enabled);
    assert_eq!(cfg.tier.restore_tier, "expedited");
    // TOML value preserved where env is absent.
    assert_eq!(cfg.tier.to_ia_days, 60);

    clear_storage_economy_env();
}

#[test]
fn cost_env_overrides_precedence_over_toml() {
    let _guard = STORAGE_ECONOMY_ENV_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    clear_storage_economy_env();

    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(
        &p,
        "[cost]\ninventory_source = \"report\"\nlist_concurrency = 16\n",
    )
    .unwrap();

    // SAFETY: env mutations serialized by STORAGE_ECONOMY_ENV_LOCK.
    unsafe {
        std::env::set_var("CRAB_COST_INVENTORY_SOURCE", "live");
    }

    let cfg = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent"))
        .expect("should parse with env overrides");

    // Env wins.
    assert_eq!(cfg.cost.inventory_source, "live");
    // TOML preserved where env is absent.
    assert_eq!(cfg.cost.list_concurrency, 16);

    clear_storage_economy_env();
}

#[test]
fn tier_env_malformed_values_are_ignored() {
    let _guard = STORAGE_ECONOMY_ENV_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    clear_storage_economy_env();
    // SAFETY: env mutations serialized by STORAGE_ECONOMY_ENV_LOCK.
    unsafe {
        std::env::set_var("CRAB_TIER_ENABLED", "maybe");
        std::env::set_var("CRAB_TIER_TO_IA_DAYS", "not-a-number");
    }

    let mut cfg = TierConfig::default();
    cfg.apply_env_overrides();

    // Malformed values ignored; defaults preserved.
    assert!(!cfg.enabled);
    assert_eq!(cfg.to_ia_days, 30);

    clear_storage_economy_env();
}

#[test]
fn tier_env_absent_vars_leave_baseline_untouched() {
    let _guard = STORAGE_ECONOMY_ENV_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    clear_storage_economy_env();

    let mut cfg = TierConfig {
        enabled: true,
        to_ia_days: 90,
        ..TierConfig::default()
    };
    cfg.apply_env_overrides();

    assert!(cfg.enabled);
    assert_eq!(cfg.to_ia_days, 90);
}

// --- Workflow config ---

/// Env vars used by workflow tests, cleared before each test to keep
/// the global env stable across `cargo test`'s threads.
const WORKFLOW_ENV_VARS: &[&str] = &[
    "CRAB_WORKFLOW_ENABLED",
    "CRAB_WORKFLOW_DISCOVER",
    "CRAB_WORKFLOW_PARALLELISM",
    "CRAB_WORKFLOW_GRACEFUL_SHUTDOWN_TIMEOUT_SECS",
    "CRAB_WORKFLOW_MAX_OUTS_PER_STAGE",
    "CRAB_WORKFLOW_MAX_OUT_BYTES",
    "CRAB_WORKFLOW_LOCK_TIMEOUT_SECS",
];

fn clear_workflow_env() {
    for var in WORKFLOW_ENV_VARS {
        // SAFETY: tests run in a shared process but never in parallel for
        // the same env var — the mutex below serializes access.
        unsafe {
            std::env::remove_var(var);
        }
    }
}

/// Env-mutating tests serialize on this mutex because `std::env` is
/// process-global and cargo runs tests multi-threaded by default.
static WORKFLOW_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn workflow_config_defaults() {
    let cfg = WorkflowConfig::default();
    assert!(cfg.enabled);
    assert_eq!(cfg.discover, WorkflowDiscover::Root);
    assert_eq!(cfg.parallelism, DEFAULT_WORKFLOW_PARALLELISM);
    assert_eq!(cfg.graceful_shutdown_timeout_secs, 10);
    assert_eq!(cfg.max_outs_per_stage, 10_000);
    assert_eq!(cfg.max_out_bytes, 1024 * 1024 * 1024 * 1024);
    assert_eq!(cfg.lock_timeout_secs, 600);
    assert!(cfg.remotes.is_empty());
}

#[test]
fn config_default_embeds_workflow_defaults() {
    let cfg = Config::default();
    assert_eq!(cfg.workflow, WorkflowConfig::default());
}

#[test]
fn overlay_workflow_section_parses_all_fields() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(
        &p,
        "[workflow]\nenabled = true\ndiscover = \"recursive\"\n\
             parallelism = 4\ngraceful_shutdown_timeout_secs = 30\n\
             max_outs_per_stage = 500\nmax_out_bytes = 1048576\n\
             lock_timeout_secs = 120\n",
    )
    .unwrap();

    let cfg = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent"))
        .expect("should parse workflow section");
    assert!(cfg.workflow.enabled);
    assert_eq!(cfg.workflow.discover, WorkflowDiscover::Recursive);
    assert_eq!(cfg.workflow.parallelism, 4);
    assert_eq!(cfg.workflow.graceful_shutdown_timeout_secs, 30);
    assert_eq!(cfg.workflow.max_outs_per_stage, 500);
    assert_eq!(cfg.workflow.max_out_bytes, 1_048_576);
    assert_eq!(cfg.workflow.lock_timeout_secs, 120);
    assert!(cfg.workflow.remotes.is_empty());
}

#[test]
fn overlay_workflow_named_remotes_parse() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(
        &p,
        "[workflow]\nenabled = true\n\n\
             [workflow.remotes.models]\nurl = \"crab://ml-cache/models\"\n\n\
             [workflow.remotes.metrics]\nurl = \"crab://ml-cache/metrics\"\n",
    )
    .unwrap();

    let cfg = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent"))
        .expect("should parse workflow remotes");

    assert_eq!(cfg.workflow.remotes["models"].url, "crab://ml-cache/models");
    assert_eq!(
        cfg.workflow.remotes["metrics"].url,
        "crab://ml-cache/metrics"
    );
}

#[test]
fn overlay_workflow_partial_preserves_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(&p, "[workflow]\nenabled = true\n").unwrap();

    let cfg = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent"))
        .expect("should parse partial workflow section");
    assert!(cfg.workflow.enabled);
    // Non-overridden fields keep their defaults
    assert_eq!(cfg.workflow.parallelism, DEFAULT_WORKFLOW_PARALLELISM);
    assert_eq!(cfg.workflow.discover, WorkflowDiscover::Root);
    assert_eq!(cfg.workflow.max_outs_per_stage, 10_000);
}

#[test]
fn overlay_accepts_hydra_section_without_disabling_workflow() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(
        &p,
        "[workflow]\nenabled = true\n\n[hydra]\nenabled = true\nconfig_dir = \"conf\"\nconfig_name = \"config.yaml\"\n",
    )
    .unwrap();

    let cfg = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent"))
        .expect("should parse hydra section");

    assert!(cfg.workflow.enabled);
}

#[test]
fn workflow_env_overrides_apply() {
    let _guard = WORKFLOW_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_workflow_env();
    // SAFETY: env mutations serialized by WORKFLOW_ENV_LOCK; cleared at end.
    unsafe {
        std::env::set_var("CRAB_WORKFLOW_ENABLED", "true");
        std::env::set_var("CRAB_WORKFLOW_DISCOVER", "recursive");
        std::env::set_var("CRAB_WORKFLOW_PARALLELISM", "8");
        std::env::set_var("CRAB_WORKFLOW_GRACEFUL_SHUTDOWN_TIMEOUT_SECS", "25");
        std::env::set_var("CRAB_WORKFLOW_MAX_OUTS_PER_STAGE", "99");
        std::env::set_var("CRAB_WORKFLOW_MAX_OUT_BYTES", "2048");
        std::env::set_var("CRAB_WORKFLOW_LOCK_TIMEOUT_SECS", "300");
    }

    let mut cfg = WorkflowConfig::default();
    cfg.apply_env_overrides();

    assert!(cfg.enabled);
    assert_eq!(cfg.discover, WorkflowDiscover::Recursive);
    assert_eq!(cfg.parallelism, 8);
    assert_eq!(cfg.graceful_shutdown_timeout_secs, 25);
    assert_eq!(cfg.max_outs_per_stage, 99);
    assert_eq!(cfg.max_out_bytes, 2048);
    assert_eq!(cfg.lock_timeout_secs, 300);

    clear_workflow_env();
}

#[test]
fn workflow_env_bool_accepts_numeric_and_word_forms() {
    let _guard = WORKFLOW_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_workflow_env();

    for (raw, expected) in [
        ("1", true),
        ("true", true),
        ("YES", true),
        ("on", true),
        ("0", false),
        ("false", false),
        ("no", false),
        ("OFF", false),
    ] {
        // SAFETY: serialized on WORKFLOW_ENV_LOCK.
        unsafe {
            std::env::set_var("CRAB_WORKFLOW_ENABLED", raw);
        }
        let mut cfg = WorkflowConfig::default();
        cfg.apply_env_overrides();
        assert_eq!(cfg.enabled, expected, "input {raw:?}");
    }

    clear_workflow_env();
}

#[test]
fn workflow_env_malformed_values_are_ignored() {
    let _guard = WORKFLOW_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_workflow_env();
    // SAFETY: serialized on WORKFLOW_ENV_LOCK.
    unsafe {
        std::env::set_var("CRAB_WORKFLOW_ENABLED", "maybe");
        std::env::set_var("CRAB_WORKFLOW_DISCOVER", "somewhere");
        std::env::set_var("CRAB_WORKFLOW_PARALLELISM", "not-a-number");
    }

    let mut cfg = WorkflowConfig::default();
    cfg.apply_env_overrides();

    // All three values were malformed; defaults preserved.
    assert!(cfg.enabled);
    assert_eq!(cfg.discover, WorkflowDiscover::Root);
    assert_eq!(cfg.parallelism, DEFAULT_WORKFLOW_PARALLELISM);

    clear_workflow_env();
}

#[test]
fn workflow_env_absent_vars_leave_baseline_untouched() {
    let _guard = WORKFLOW_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_workflow_env();

    let mut cfg = WorkflowConfig {
        enabled: true,
        discover: WorkflowDiscover::Recursive,
        parallelism: 12,
        ..WorkflowConfig::default()
    };
    cfg.apply_env_overrides();

    assert!(cfg.enabled);
    assert_eq!(cfg.discover, WorkflowDiscover::Recursive);
    assert_eq!(cfg.parallelism, 12);
}

// --- MetaDB config ---

/// Env vars used by the metadb config tests. Cleared before each
/// test and serialized on `METADB_ENV_LOCK` because `std::env` is
/// process-global.
const METADB_ENV_VARS: &[&str] = &[
    "CRAB_METADB_FILE_INDEX_PATH",
    "CRAB_METADB_FILE_INDEX_COMPACTION_THRESHOLD",
    "CRAB_METADB_FILE_INDEX_WAL_FLUSH_SIZE",
    "CRAB_METADB_FILE_INDEX_BLOOM_BITS_PER_KEY",
    "CRAB_METADB_CHUNK_INDEX_PATH",
    "CRAB_METADB_CHUNK_INDEX_COMPACTION_THRESHOLD",
    "CRAB_METADB_CHUNK_INDEX_WAL_FLUSH_SIZE",
    "CRAB_METADB_CHUNK_INDEX_BLOOM_BITS_PER_KEY",
    "CRAB_METADB_CHUNK_INDEX_LOCAL_PATH",
    "CRAB_METADB_CHUNK_INDEX_IN_MEMORY_CEILING_BYTES",
    "CRAB_METADB_CHUNK_INDEX_CACHE_GC_GRACE",
];

fn clear_metadb_env() {
    for var in METADB_ENV_VARS {
        // SAFETY: env mutations serialized by METADB_ENV_LOCK.
        unsafe {
            std::env::remove_var(var);
        }
    }
}

static METADB_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn metadb_toml_default_is_empty() {
    let toml = MetaDbTomlConfig::default();
    assert!(toml.file_index.path.is_none());
    assert!(toml.file_index.compaction_threshold.is_none());
    assert!(toml.file_index.wal_flush_size.is_none());
    assert!(toml.file_index.bloom_bits_per_key.is_none());
    assert!(toml.chunk_index.db.path.is_none());
    assert!(toml.chunk_index.db.compaction_threshold.is_none());
    assert!(toml.chunk_index.db.wal_flush_size.is_none());
    assert!(toml.chunk_index.db.bloom_bits_per_key.is_none());
    assert!(toml.chunk_index.local_path.is_none());
    assert!(toml.chunk_index.in_memory_ceiling_bytes.is_none());
    assert!(toml.chunk_index.cache_gc_grace.is_none());
}

#[test]
fn metadb_section_absent_deserializes_cleanly_with_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    // Intentionally no `[metadb]` section.
    std::fs::write(&p, "upload_concurrency = 16\n").unwrap();

    let _guard = METADB_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_metadb_env();

    let cfg = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent"))
        .expect("missing [metadb] should resolve with defaults");
    assert!(cfg.metadb.file_index.path.is_none());
    assert!(cfg.metadb.chunk_index.db.path.is_none());
    assert!(cfg.metadb.chunk_index.in_memory_ceiling_bytes.is_none());
}

#[test]
fn metadb_toml_parses_full_section() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(
        &p,
        r#"
[metadb.file_index]
path = "custom/file_index_db/"
compaction_threshold = 8
wal_flush_size = 8388608
bloom_bits_per_key = 12

[metadb.chunk_index]
path = "custom/chunk_index_db/"
compaction_threshold = 6
wal_flush_size = 6291456
bloom_bits_per_key = 14
local_path = "/var/cache/crab/chunk-index.sqlite"
in_memory_ceiling_bytes = 2147483648
cache_gc_grace = 5
"#,
    )
    .unwrap();

    let _guard = METADB_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_metadb_env();

    let cfg = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent"))
        .expect("full [metadb] section should parse");

    assert_eq!(
        cfg.metadb.file_index.path.as_deref(),
        Some("custom/file_index_db/")
    );
    assert_eq!(cfg.metadb.file_index.compaction_threshold, Some(8));
    assert_eq!(cfg.metadb.file_index.wal_flush_size, Some(8 * 1024 * 1024));
    assert_eq!(cfg.metadb.file_index.bloom_bits_per_key, Some(12));

    assert_eq!(
        cfg.metadb.chunk_index.db.path.as_deref(),
        Some("custom/chunk_index_db/")
    );
    assert_eq!(cfg.metadb.chunk_index.db.compaction_threshold, Some(6));
    assert_eq!(
        cfg.metadb.chunk_index.db.wal_flush_size,
        Some(6 * 1024 * 1024)
    );
    assert_eq!(cfg.metadb.chunk_index.db.bloom_bits_per_key, Some(14));
    assert_eq!(
        cfg.metadb.chunk_index.local_path.as_deref(),
        Some(std::path::Path::new("/var/cache/crab/chunk-index.sqlite"))
    );
    assert_eq!(
        cfg.metadb.chunk_index.in_memory_ceiling_bytes,
        Some(2 * 1024 * 1024 * 1024)
    );
    assert_eq!(cfg.metadb.chunk_index.cache_gc_grace, Some(5));
}

#[test]
fn metadb_env_overrides_apply_all_vars() {
    let _guard = METADB_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_metadb_env();
    // SAFETY: env mutations serialized by METADB_ENV_LOCK.
    unsafe {
        std::env::set_var("CRAB_METADB_FILE_INDEX_PATH", "env/file_index_db/");
        std::env::set_var("CRAB_METADB_FILE_INDEX_COMPACTION_THRESHOLD", "9");
        std::env::set_var("CRAB_METADB_FILE_INDEX_WAL_FLUSH_SIZE", "1048576");
        std::env::set_var("CRAB_METADB_FILE_INDEX_BLOOM_BITS_PER_KEY", "11");
        std::env::set_var("CRAB_METADB_CHUNK_INDEX_PATH", "env/chunk_index_db/");
        std::env::set_var("CRAB_METADB_CHUNK_INDEX_COMPACTION_THRESHOLD", "7");
        std::env::set_var("CRAB_METADB_CHUNK_INDEX_WAL_FLUSH_SIZE", "2097152");
        std::env::set_var("CRAB_METADB_CHUNK_INDEX_BLOOM_BITS_PER_KEY", "13");
        std::env::set_var(
            "CRAB_METADB_CHUNK_INDEX_LOCAL_PATH",
            "/tmp/env-chunk-index.sqlite",
        );
        std::env::set_var(
            "CRAB_METADB_CHUNK_INDEX_IN_MEMORY_CEILING_BYTES",
            "536870912",
        );
        std::env::set_var("CRAB_METADB_CHUNK_INDEX_CACHE_GC_GRACE", "7");
    }

    let mut toml = MetaDbTomlConfig::default();
    toml.apply_env_overrides();

    assert_eq!(toml.file_index.path.as_deref(), Some("env/file_index_db/"));
    assert_eq!(toml.file_index.compaction_threshold, Some(9));
    assert_eq!(toml.file_index.wal_flush_size, Some(1024 * 1024));
    assert_eq!(toml.file_index.bloom_bits_per_key, Some(11));

    assert_eq!(
        toml.chunk_index.db.path.as_deref(),
        Some("env/chunk_index_db/")
    );
    assert_eq!(toml.chunk_index.db.compaction_threshold, Some(7));
    assert_eq!(toml.chunk_index.db.wal_flush_size, Some(2 * 1024 * 1024));
    assert_eq!(toml.chunk_index.db.bloom_bits_per_key, Some(13));
    assert_eq!(
        toml.chunk_index.local_path.as_deref(),
        Some(std::path::Path::new("/tmp/env-chunk-index.sqlite"))
    );
    assert_eq!(
        toml.chunk_index.in_memory_ceiling_bytes,
        Some(512 * 1024 * 1024)
    );
    assert_eq!(toml.chunk_index.cache_gc_grace, Some(7));

    clear_metadb_env();
}

#[test]
fn metadb_env_malformed_values_are_ignored() {
    let _guard = METADB_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_metadb_env();
    // SAFETY: env mutations serialized by METADB_ENV_LOCK.
    unsafe {
        std::env::set_var(
            "CRAB_METADB_FILE_INDEX_COMPACTION_THRESHOLD",
            "not-a-number",
        );
        std::env::set_var("CRAB_METADB_CHUNK_INDEX_CACHE_GC_GRACE", "negative? nope");
    }

    let mut toml = MetaDbTomlConfig::default();
    toml.apply_env_overrides();

    // Malformed values dropped; baseline untouched.
    assert!(toml.file_index.compaction_threshold.is_none());
    assert!(toml.chunk_index.cache_gc_grace.is_none());

    clear_metadb_env();
}

#[test]
fn metadb_env_absent_vars_leave_baseline_untouched() {
    let _guard = METADB_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_metadb_env();

    let mut toml = MetaDbTomlConfig::default();
    toml.file_index.compaction_threshold = Some(42);
    toml.chunk_index.cache_gc_grace = Some(99);
    toml.apply_env_overrides();

    assert_eq!(toml.file_index.compaction_threshold, Some(42));
    assert_eq!(toml.chunk_index.cache_gc_grace, Some(99));
}

#[test]
fn metadb_env_overrides_precedence_over_toml() {
    let _guard = METADB_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_metadb_env();

    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(
        &p,
        r#"
[metadb.file_index]
path = "toml/file_index_db/"
compaction_threshold = 4

[metadb.chunk_index]
cache_gc_grace = 2
"#,
    )
    .unwrap();

    // SAFETY: env mutations serialized by METADB_ENV_LOCK.
    unsafe {
        std::env::set_var("CRAB_METADB_FILE_INDEX_PATH", "env/file_index_db/");
        std::env::set_var("CRAB_METADB_CHUNK_INDEX_CACHE_GC_GRACE", "10");
    }

    let cfg = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent"))
        .expect("env+TOML merge should parse");

    // Env wins where set.
    assert_eq!(
        cfg.metadb.file_index.path.as_deref(),
        Some("env/file_index_db/")
    );
    assert_eq!(cfg.metadb.chunk_index.cache_gc_grace, Some(10));
    // TOML preserved where env is absent.
    assert_eq!(cfg.metadb.file_index.compaction_threshold, Some(4));

    clear_metadb_env();
}

#[test]
fn build_metadb_config_defaults_without_toml() {
    let _guard = METADB_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_metadb_env();

    let cfg = Config::default();
    let meta = cfg.build_metadb_config("org/my-repo");
    assert_eq!(meta.file_index_path, "org/my-repo/file_index_db/");
    assert_eq!(meta.chunk_index_path, ".crab/chunk_index_db/");
    // Default engine tunables live on each metadata database.
    assert_eq!(meta.file_index.compaction_threshold, 4);
    assert_eq!(meta.file_index.wal_flush_size, 4 * 1024 * 1024);
    assert_eq!(meta.file_index.bloom_bits_per_key, 10);
    assert_eq!(meta.chunk_index.wal_flush_size, 64 * 1024 * 1024);
    assert_eq!(meta.cache_gc_grace, 3);
    assert_eq!(meta.in_memory_ceiling_bytes, 1024 * 1024 * 1024);
}

#[test]
fn build_metadb_config_applies_toml_and_env() {
    let _guard = METADB_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_metadb_env();

    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(
        &p,
        r#"
[metadb.file_index]
path = "toml/file_index_db/"
compaction_threshold = 8
wal_flush_size = 8388608
bloom_bits_per_key = 12

[metadb.chunk_index]
path = "toml/chunk_index_db/"
in_memory_ceiling_bytes = 536870912
cache_gc_grace = 5
"#,
    )
    .unwrap();

    // Env wins over TOML: override the in-memory ceiling.
    // SAFETY: env mutations serialized by METADB_ENV_LOCK.
    unsafe {
        std::env::set_var(
            "CRAB_METADB_CHUNK_INDEX_IN_MEMORY_CEILING_BYTES",
            "268435456",
        );
    }

    let cfg =
        Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent")).expect("should resolve");
    let meta = cfg.build_metadb_config("org/my-repo");

    // Paths — TOML wins over derived defaults.
    assert_eq!(meta.file_index_path, "toml/file_index_db/");
    assert_eq!(meta.chunk_index_path, "toml/chunk_index_db/");

    // File-index engine tunables come from its TOML section.
    assert_eq!(meta.file_index.compaction_threshold, 8);
    assert_eq!(meta.file_index.wal_flush_size, 8 * 1024 * 1024);
    assert_eq!(meta.file_index.bloom_bits_per_key, 12);

    // chunk_index-only — env overrides TOML.
    assert_eq!(meta.in_memory_ceiling_bytes, 256 * 1024 * 1024);
    // cache_gc_grace came from TOML (env absent for it).
    assert_eq!(meta.cache_gc_grace, 5);

    clear_metadb_env();
}

#[test]
fn build_metadb_config_applies_chunk_index_tunables() {
    let _guard = METADB_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_metadb_env();

    let mut cfg = Config::default();
    cfg.metadb.chunk_index.db.compaction_threshold = Some(6);
    cfg.metadb.chunk_index.db.wal_flush_size = Some(2 * 1024 * 1024);
    cfg.metadb.chunk_index.db.bloom_bits_per_key = Some(15);

    let meta = cfg.build_metadb_config("org/my-repo");
    assert_eq!(meta.chunk_index.compaction_threshold, 6);
    assert_eq!(meta.chunk_index.wal_flush_size, 2 * 1024 * 1024);
    assert_eq!(meta.chunk_index.bloom_bits_per_key, 15);
}

#[test]
fn build_metadb_config_trims_trailing_slash_on_repo_prefix() {
    let cfg = Config::default();
    let meta = cfg.build_metadb_config("org/my-repo/");
    assert_eq!(meta.file_index_path, "org/my-repo/file_index_db/");
}

#[test]
fn metadb_toml_deny_unknown_fields() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(
        &p,
        r#"
[metadb.file_index]
unknown_key = "should fail"
"#,
    )
    .unwrap();

    let err = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent"))
        .expect_err("unknown key under [metadb.file_index] should fail");
    assert!(matches!(
        err,
        super::super::error::CrabError::Configuration { .. }
    ));
}

// --- Cache service auth config ---

/// Env vars used by cache auth tests. Serialized on `CACHE_ENV_LOCK`.
const CACHE_ENV_VARS: &[&str] = &[CACHE_SERVICE_URL_ENV, "CRAB_CACHE_PSK", "CRAB_CACHE_TOKEN"];

static CACHE_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn clear_cache_env() {
    for var in CACHE_ENV_VARS {
        // SAFETY: serialized on CACHE_ENV_LOCK.
        unsafe {
            std::env::remove_var(var);
        }
    }
}

#[test]
fn cache_auth_defaults_to_none() {
    let _guard = CACHE_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_cache_env();

    let cfg = Config::resolve_local_from(None, PathBuf::from("/nonexistent")).unwrap();
    assert_eq!(cfg.cache.service_auth, ServiceAuth::None);
    assert!(cfg.cache.service_ca_cert.is_none());
    assert!(cfg.cache.service_client_cert.is_none());
    assert!(cfg.cache.service_client_key.is_none());
}

#[test]
fn cache_auth_psk_from_toml() {
    let _guard = CACHE_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_cache_env();

    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(
        &p,
        r#"
[cache]
service_url = "https://cache.example.com:8443"
service_auth = "psk"
service_psk = "my-secret-key"
"#,
    )
    .unwrap();

    let cfg = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent")).unwrap();
    assert_eq!(
        cfg.cache.service_auth,
        ServiceAuth::Psk("my-secret-key".into())
    );
    assert_eq!(
        cfg.cache.service_url.as_deref(),
        Some("https://cache.example.com:8443")
    );
}

#[test]
fn cache_auth_psk_env_overrides_toml() {
    let _guard = CACHE_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_cache_env();

    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(
        &p,
        r#"
[cache]
service_auth = "psk"
service_psk = "toml-key"
"#,
    )
    .unwrap();

    // SAFETY: serialized on CACHE_ENV_LOCK.
    unsafe {
        std::env::set_var("CRAB_CACHE_PSK", "env-key");
    }

    let cfg = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent")).unwrap();
    assert_eq!(cfg.cache.service_auth, ServiceAuth::Psk("env-key".into()));

    clear_cache_env();
}

#[test]
fn cache_service_url_env_overrides_toml() {
    let _guard = CACHE_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_cache_env();

    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(
        &p,
        r#"
[cache]
service_url = "https://toml-cache.example.com:8443"
"#,
    )
    .unwrap();

    // SAFETY: serialized on CACHE_ENV_LOCK.
    unsafe {
        std::env::set_var(
            CACHE_SERVICE_URL_ENV,
            " https://env-cache.example.com:9443 ",
        );
    }

    let cfg = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent")).unwrap();
    assert_eq!(
        cfg.cache.service_url.as_deref(),
        Some("https://env-cache.example.com:9443")
    );

    clear_cache_env();
}

#[test]
fn empty_cache_service_url_env_is_ignored() {
    let _guard = CACHE_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_cache_env();

    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(
        &p,
        r#"
[cache]
service_url = "https://toml-cache.example.com:8443"
"#,
    )
    .unwrap();

    // SAFETY: serialized on CACHE_ENV_LOCK.
    unsafe {
        std::env::set_var(CACHE_SERVICE_URL_ENV, "  ");
    }

    let cfg = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent")).unwrap();
    assert_eq!(
        cfg.cache.service_url.as_deref(),
        Some("https://toml-cache.example.com:8443")
    );

    clear_cache_env();
}

#[test]
fn cache_auth_bearer_from_file() {
    let _guard = CACHE_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_cache_env();

    let dir = tempfile::tempdir().unwrap();
    let token_file = dir.path().join("cache-token");
    std::fs::write(&token_file, "  file-token-value  \n").unwrap();

    let p = dir.path().join("config.toml");
    std::fs::write(
        &p,
        format!(
            r#"
[cache]
service_auth = "bearer"
service_token_path = "{}"
"#,
            token_file.display()
        ),
    )
    .unwrap();

    let cfg = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent")).unwrap();
    assert_eq!(
        cfg.cache.service_auth,
        ServiceAuth::Bearer("file-token-value".into())
    );
}

#[test]
fn cache_auth_bearer_env_overrides_file() {
    let _guard = CACHE_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_cache_env();

    let dir = tempfile::tempdir().unwrap();
    let token_file = dir.path().join("cache-token");
    std::fs::write(&token_file, "file-token").unwrap();

    let p = dir.path().join("config.toml");
    std::fs::write(
        &p,
        format!(
            r#"
[cache]
service_auth = "bearer"
service_token_path = "{}"
"#,
            token_file.display()
        ),
    )
    .unwrap();

    // SAFETY: serialized on CACHE_ENV_LOCK.
    unsafe {
        std::env::set_var("CRAB_CACHE_TOKEN", "env-token");
    }

    let cfg = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent")).unwrap();
    assert_eq!(
        cfg.cache.service_auth,
        ServiceAuth::Bearer("env-token".into())
    );

    clear_cache_env();
}

#[test]
fn cache_auth_env_psk_without_toml_section() {
    let _guard = CACHE_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_cache_env();

    // SAFETY: serialized on CACHE_ENV_LOCK.
    unsafe {
        std::env::set_var("CRAB_CACHE_PSK", "env-only-psk");
    }

    let cfg = Config::resolve_local_from(None, PathBuf::from("/nonexistent")).unwrap();
    assert_eq!(
        cfg.cache.service_auth,
        ServiceAuth::Psk("env-only-psk".into())
    );

    clear_cache_env();
}

#[test]
fn cache_auth_env_token_without_toml_section() {
    let _guard = CACHE_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_cache_env();

    // SAFETY: serialized on CACHE_ENV_LOCK.
    unsafe {
        std::env::set_var("CRAB_CACHE_TOKEN", "env-only-token");
    }

    let cfg = Config::resolve_local_from(None, PathBuf::from("/nonexistent")).unwrap();
    assert_eq!(
        cfg.cache.service_auth,
        ServiceAuth::Bearer("env-only-token".into())
    );

    clear_cache_env();
}

#[test]
fn cache_auth_psk_env_wins_over_token_env() {
    let _guard = CACHE_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_cache_env();

    // SAFETY: serialized on CACHE_ENV_LOCK.
    unsafe {
        std::env::set_var("CRAB_CACHE_PSK", "psk-value");
        std::env::set_var("CRAB_CACHE_TOKEN", "token-value");
    }

    let cfg = Config::resolve_local_from(None, PathBuf::from("/nonexistent")).unwrap();
    // PSK takes priority when both are set.
    assert_eq!(cfg.cache.service_auth, ServiceAuth::Psk("psk-value".into()));

    clear_cache_env();
}

#[test]
fn cache_service_ca_cert_from_toml() {
    let _guard = CACHE_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_cache_env();

    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(
        &p,
        r#"
[cache]
service_ca_cert = "/etc/crab/cache-ca.pem"
"#,
    )
    .unwrap();

    let cfg = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent")).unwrap();
    assert_eq!(
        cfg.cache.service_ca_cert.as_deref(),
        Some(std::path::Path::new("/etc/crab/cache-ca.pem"))
    );
}

#[test]
fn cache_service_mtls_from_toml() {
    let _guard = CACHE_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_cache_env();

    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(
        &p,
        r#"
[cache]
service_auth = "mtls"
service_ca_cert = "/etc/crab/cache-ca.pem"
service_client_cert = "/etc/crab/cache-client.pem"
service_client_key = "/etc/crab/cache-client-key.pem"
"#,
    )
    .unwrap();

    let cfg = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent")).unwrap();
    assert_eq!(cfg.cache.service_auth, ServiceAuth::Mtls);
    assert_eq!(
        cfg.cache.service_ca_cert.as_deref(),
        Some(std::path::Path::new("/etc/crab/cache-ca.pem"))
    );
    assert_eq!(
        cfg.cache.service_client_cert.as_deref(),
        Some(std::path::Path::new("/etc/crab/cache-client.pem"))
    );
    assert_eq!(
        cfg.cache.service_client_key.as_deref(),
        Some(std::path::Path::new("/etc/crab/cache-client-key.pem"))
    );
}

#[test]
fn cache_service_mtls_rejects_half_configured_identity() {
    let _guard = CACHE_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_cache_env();

    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(
        &p,
        r#"
[cache]
service_auth = "mtls"
service_client_cert = "/etc/crab/cache-client.pem"
"#,
    )
    .unwrap();

    let err = Config::resolve_local_from(Some(p), PathBuf::from("/nonexistent"))
        .expect_err("half-configured mTLS identity should fail");
    match err {
        crate::core::CrabError::Configuration { key, origin } => {
            assert_eq!(origin, "cache");
            assert!(key.contains("service_client_cert"));
        }
        other => panic!("expected Configuration, got {other:?}"),
    }
}
