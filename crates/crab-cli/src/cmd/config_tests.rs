use super::*;

fn internal_config_path(dir: &Path) -> PathBuf {
    dir.join(".crab").join("local.toml")
}

fn setup_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".crab")).unwrap();
    dir
}

#[test]
fn set_and_get_bool_key() {
    let dir = setup_dir();
    let path = internal_config_path(dir.path());

    run_internal_config_set("checkout.lazy", "true", &path).unwrap();

    let table = read_toml(&path).unwrap();
    assert_eq!(table["checkout"]["lazy"], toml::Value::Boolean(true));
}

#[test]
fn set_bool_false() {
    let dir = setup_dir();
    let path = internal_config_path(dir.path());

    run_internal_config_set("hydrate.auto", "false", &path).unwrap();

    let table = read_toml(&path).unwrap();
    assert_eq!(table["hydrate"]["auto"], toml::Value::Boolean(false));
}

#[test]
fn set_aws_profile_is_local() {
    let dir = setup_dir();
    let path = internal_config_path(dir.path());

    run_internal_config_set("auth.aws_profile", "ml-team", &path).unwrap();

    let table = read_toml(&path).unwrap();
    assert_eq!(
        table["auth"]["aws_profile"],
        toml::Value::String("ml-team".to_owned())
    );
}

#[test]
fn set_push_max_cas_retries() {
    let dir = setup_dir();
    let path = internal_config_path(dir.path());

    run_internal_config_set("push.max_cas_retries", "128", &path).unwrap();

    let table = read_toml(&path).unwrap();
    assert_eq!(table["push"]["max_cas_retries"], toml::Value::Integer(128));
}

#[test]
fn set_hydra_config_keys() {
    let dir = setup_dir();
    let path = internal_config_path(dir.path());

    run_internal_config_set("hydra.enabled", "true", &path).unwrap();
    run_internal_config_set("hydra.config_dir", "settings", &path).unwrap();
    run_internal_config_set("hydra.config_name", "experiment.yaml", &path).unwrap();

    let table = read_toml(&path).unwrap();
    assert_eq!(table["hydra"]["enabled"], toml::Value::Boolean(true));
    assert_eq!(
        table["hydra"]["config_dir"],
        toml::Value::String("settings".into())
    );
    assert_eq!(
        table["hydra"]["config_name"],
        toml::Value::String("experiment.yaml".into())
    );
}

#[test]
fn set_workflow_config_keys() {
    let mut table = toml::Table::new();
    set_dotted_key(&mut table, "workflow.enabled", "true").unwrap();
    set_dotted_key(&mut table, "workflow.discover", "recursive").unwrap();
    set_dotted_key(&mut table, "workflow.lockfile", "split").unwrap();
    set_dotted_key(&mut table, "workflow.parallelism", "4").unwrap();
    set_dotted_key(&mut table, "workflow.graceful_shutdown_timeout_secs", "9").unwrap();
    set_dotted_key(&mut table, "workflow.max_outs_per_stage", "16").unwrap();
    set_dotted_key(&mut table, "workflow.max_out_bytes", "1048576").unwrap();
    set_dotted_key(&mut table, "workflow.lock_timeout_secs", "30").unwrap();
    set_dotted_key(&mut table, "workflow.remote_cache_readonly", "true").unwrap();
    assert_eq!(table["workflow"]["enabled"], toml::Value::Boolean(true));
    assert_eq!(
        table["workflow"]["discover"],
        toml::Value::String("recursive".into())
    );
    assert_eq!(
        table["workflow"]["lockfile"],
        toml::Value::String("split".into())
    );
    assert_eq!(table["workflow"]["parallelism"], toml::Value::Integer(4));
    assert_eq!(
        table["workflow"]["graceful_shutdown_timeout_secs"],
        toml::Value::Integer(9)
    );
    assert_eq!(
        table["workflow"]["max_outs_per_stage"],
        toml::Value::Integer(16)
    );
    assert_eq!(
        table["workflow"]["max_out_bytes"],
        toml::Value::Integer(1048576)
    );
    assert_eq!(
        table["workflow"]["lock_timeout_secs"],
        toml::Value::Integer(30)
    );
    assert_eq!(
        table["workflow"]["remote_cache_readonly"],
        toml::Value::Boolean(true)
    );
}

#[test]
fn workflow_enum_values_validate() {
    let mut table = toml::Table::new();

    let err = set_dotted_key(&mut table, "workflow.discover", "everywhere").unwrap_err();
    assert!(matches!(err, CrabError::Configuration { .. }));

    let err = set_dotted_key(&mut table, "workflow.lockfile", "many").unwrap_err();
    assert!(matches!(err, CrabError::Configuration { .. }));
}

#[test]
fn cache_cap_can_be_removed_without_losing_other_settings() {
    let dir = setup_dir();
    let path = internal_config_path(dir.path());
    run_internal_config_set("checkout.lazy", "true", &path).unwrap();
    run_internal_config_set("cache.max_bytes", "1024", &path).unwrap();
    run_internal_config_set("cache.max_bytes", "unlimited", &path).unwrap();
    let before = std::fs::read(&path).unwrap();
    for invalid in ["-1", "invalid", "9223372036854775808"] {
        assert!(run_internal_config_set("cache.max_bytes", invalid, &path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }
    let table = read_toml(&path).unwrap();
    assert_eq!(table["cache"]["max_bytes"].as_str(), Some("unlimited"));
    assert_eq!(table["checkout"]["lazy"].as_bool(), Some(true));
}

#[test]
fn set_cache_service_config_keys() {
    let dir = setup_dir();
    let path = internal_config_path(dir.path());

    run_internal_config_set("cache.service_url", "https://cache.internal:8443", &path).unwrap();
    run_internal_config_set("cache.service_mode", "CACHE+DEDUP", &path).unwrap();
    run_internal_config_set("cache.push_warming", "true", &path).unwrap();
    run_internal_config_set("cache.max_bytes", "536870912", &path).unwrap();
    run_internal_config_set("cache.chunk_cache_dir", "/var/cache/crab/chunks", &path).unwrap();
    run_internal_config_set("cache.service_auth", "PSK", &path).unwrap();
    run_internal_config_set("cache.service_auth", "mTLS", &path).unwrap();
    run_internal_config_set(
        "cache.service_token_path",
        "/run/secrets/cache-token",
        &path,
    )
    .unwrap();
    run_internal_config_set("cache.service_ca_cert", "/etc/crab/cache-ca.pem", &path).unwrap();
    run_internal_config_set(
        "cache.service_client_cert",
        "/etc/crab/cache-client.pem",
        &path,
    )
    .unwrap();
    run_internal_config_set(
        "cache.service_client_key",
        "/etc/crab/cache-client-key.pem",
        &path,
    )
    .unwrap();

    let table = read_toml(&path).unwrap();
    assert_eq!(
        table["cache"]["service_url"],
        toml::Value::String("https://cache.internal:8443".into())
    );
    assert_eq!(
        table["cache"]["service_mode"],
        toml::Value::String("cache+dedup".into())
    );
    assert_eq!(table["cache"]["push_warming"], toml::Value::Boolean(true));
    assert_eq!(
        table["cache"]["max_bytes"],
        toml::Value::Integer(536_870_912)
    );
    assert_eq!(
        table["cache"]["chunk_cache_dir"],
        toml::Value::String("/var/cache/crab/chunks".into())
    );
    assert_eq!(
        table["cache"]["service_auth"],
        toml::Value::String("mtls".into())
    );
    assert_eq!(
        table["cache"]["service_token_path"],
        toml::Value::String("/run/secrets/cache-token".into())
    );
    assert_eq!(
        table["cache"]["service_ca_cert"],
        toml::Value::String("/etc/crab/cache-ca.pem".into())
    );
    assert_eq!(
        table["cache"]["service_client_cert"],
        toml::Value::String("/etc/crab/cache-client.pem".into())
    );
    assert_eq!(
        table["cache"]["service_client_key"],
        toml::Value::String("/etc/crab/cache-client-key.pem".into())
    );
}

#[test]
fn cache_service_enums_validate() {
    let dir = setup_dir();
    let path = internal_config_path(dir.path());

    let err = run_internal_config_set("cache.service_mode", "both", &path).unwrap_err();
    assert!(matches!(err, CrabError::Configuration { .. }));

    let err = run_internal_config_set("cache.service_auth", "oauth", &path).unwrap_err();
    assert!(matches!(err, CrabError::Configuration { .. }));
}

#[test]
fn set_array_appends() {
    let dir = setup_dir();
    let path = internal_config_path(dir.path());

    run_internal_config_set("hydrate.include", "*.safetensors", &path).unwrap();
    run_internal_config_set("hydrate.include", "data/**", &path).unwrap();

    let table = read_toml(&path).unwrap();
    let arr = table["hydrate"]["include"].as_array().unwrap();
    assert_eq!(arr.len(), 2);
    assert_eq!(arr[0].as_str().unwrap(), "*.safetensors");
    assert_eq!(arr[1].as_str().unwrap(), "data/**");
}

#[test]
fn set_exclude_appends() {
    let dir = setup_dir();
    let path = internal_config_path(dir.path());

    run_internal_config_set("hydrate.exclude", "archive/**", &path).unwrap();

    let table = read_toml(&path).unwrap();
    let arr = table["hydrate"]["exclude"].as_array().unwrap();
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0].as_str().unwrap(), "archive/**");
}

#[test]
fn get_missing_key_prints_nothing() {
    let dir = setup_dir();
    let path = internal_config_path(dir.path());

    run_internal_config_get("checkout.lazy", &path, OutputMode::Text).unwrap();
}

#[test]
fn get_bool_key() {
    let dir = setup_dir();
    let path = internal_config_path(dir.path());

    run_internal_config_set("checkout.lazy", "true", &path).unwrap();
    run_internal_config_get("checkout.lazy", &path, OutputMode::Text).unwrap();
}

#[test]
fn get_array_key() {
    let dir = setup_dir();
    let path = internal_config_path(dir.path());

    run_internal_config_set("hydrate.include", "*.bin", &path).unwrap();
    run_internal_config_get("hydrate.include", &path, OutputMode::Text).unwrap();
}

#[test]
fn invalid_key_rejected() {
    let err = validate_key("bogus.key").unwrap_err();
    assert!(
        matches!(err, CrabError::InvalidConfigKey { .. }),
        "expected InvalidConfigKey error, got: {err}",
    );
}

#[test]
fn invalid_key_error_lists_valid_keys() {
    let err = validate_key("bogus.key").unwrap_err();
    let msg = err.to_string();
    // Should contain at least one valid key.
    assert!(
        msg.contains("remote.url"),
        "error should list valid keys: {msg}"
    );
    assert!(
        msg.contains("checkout.lazy"),
        "error should list valid keys: {msg}"
    );
}

#[test]
fn invalid_bool_value_rejected() {
    let dir = setup_dir();
    let path = internal_config_path(dir.path());

    let err = run_internal_config_set("checkout.lazy", "yes", &path).unwrap_err();
    assert!(
        matches!(err, CrabError::Configuration { .. }),
        "expected Configuration error, got: {err}",
    );
}

#[test]
fn set_creates_parent_directory() {
    let dir = tempfile::tempdir().unwrap();
    let path = internal_config_path(dir.path());

    run_internal_config_set("checkout.lazy", "true", &path).unwrap();

    assert!(path.exists(), "config file should have been created");
    let table = read_toml(&path).unwrap();
    assert_eq!(table["checkout"]["lazy"], toml::Value::Boolean(true));
}

#[test]
fn set_preserves_existing_keys() {
    let dir = setup_dir();
    let path = internal_config_path(dir.path());

    run_internal_config_set("checkout.lazy", "true", &path).unwrap();
    run_internal_config_set("hydrate.auto", "true", &path).unwrap();

    let table = read_toml(&path).unwrap();
    assert_eq!(table["checkout"]["lazy"], toml::Value::Boolean(true));
    assert_eq!(table["hydrate"]["auto"], toml::Value::Boolean(true));
}

#[test]
fn set_bool_overwrites_previous_value() {
    let dir = setup_dir();
    let path = internal_config_path(dir.path());

    run_internal_config_set("checkout.lazy", "true", &path).unwrap();
    run_internal_config_set("checkout.lazy", "false", &path).unwrap();

    let table = read_toml(&path).unwrap();
    assert_eq!(table["checkout"]["lazy"], toml::Value::Boolean(false));
}

#[test]
fn get_nonexistent_file_prints_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nonexistent/config.toml");

    run_internal_config_get("checkout.lazy", &path, OutputMode::Text).unwrap();
}

#[test]
fn bool_parsing_case_insensitive() {
    let dir = setup_dir();
    let path = internal_config_path(dir.path());

    run_internal_config_set("checkout.lazy", "True", &path).unwrap();
    let table = read_toml(&path).unwrap();
    assert_eq!(table["checkout"]["lazy"], toml::Value::Boolean(true));

    run_internal_config_set("checkout.lazy", "FALSE", &path).unwrap();
    let table = read_toml(&path).unwrap();
    assert_eq!(table["checkout"]["lazy"], toml::Value::Boolean(false));
}

// --- Project config tests ---

#[test]
fn project_config_set_and_get_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(CONFIG_FILE_NAME);

    // Manually set and read to test the core logic.
    let mut table = toml::Table::new();
    set_dotted_key(&mut table, "remote.url", "crab://bucket/repo").unwrap();

    // Write atomically.
    let body = toml::to_string_pretty(&table).unwrap();
    std::fs::write(&path, format!("# Crab project configuration\n\n{body}")).unwrap();

    // Read back.
    let loaded = read_toml(&path).unwrap();
    let value = resolve_dotted_key(&loaded, "remote.url").unwrap();
    assert_eq!(value, "crab://bucket/repo");
}

#[test]
fn project_config_track_patterns_appends() {
    let mut table = toml::Table::new();
    set_dotted_key(&mut table, "track.patterns", "*.bin").unwrap();
    set_dotted_key(&mut table, "track.patterns", "*.safetensors").unwrap();

    let value = resolve_dotted_key(&table, "track.patterns").unwrap();
    assert!(value.contains("*.bin"));
    assert!(value.contains("*.safetensors"));
}

#[test]
fn project_config_hydrate_default_validates() {
    let mut table = toml::Table::new();
    set_dotted_key(&mut table, "hydrate.default", "lazy").unwrap();
    let value = resolve_dotted_key(&table, "hydrate.default").unwrap();
    assert_eq!(value, "lazy");

    set_dotted_key(&mut table, "hydrate.default", "eager").unwrap();
    let value = resolve_dotted_key(&table, "hydrate.default").unwrap();
    assert_eq!(value, "eager");

    let err = set_dotted_key(&mut table, "hydrate.default", "invalid").unwrap_err();
    assert!(matches!(err, CrabError::Configuration { .. }));
}

#[test]
fn project_config_storage_provider_validates() {
    let mut table = toml::Table::new();
    set_dotted_key(&mut table, "auth.storage_provider", "gcs").unwrap();
    let value = resolve_dotted_key(&table, "auth.storage_provider").unwrap();
    assert_eq!(value, "gcs");

    let err = set_dotted_key(&mut table, "auth.storage_provider", "dropbox").unwrap_err();
    assert!(matches!(err, CrabError::Configuration { .. }));
}

#[test]
fn project_key_detection() {
    assert!(is_project_key("remote.url"));
    assert!(is_project_key("track.patterns"));
    assert!(is_project_key("auth.provider"));
    assert!(is_project_key("auth.storage_provider"));
    assert!(!is_project_key("checkout.lazy"));
    assert!(!is_project_key("push.thin_packs"));
}

#[test]
fn validate_key_accepts_all_known_keys() {
    for key in PROJECT_KEYS.iter().chain(INTERNAL_KEYS.iter()) {
        validate_key(key).unwrap_or_else(|_| panic!("key {key} should be valid"));
    }
}

#[test]
fn resolve_dotted_key_returns_empty_for_missing() {
    let table = toml::Table::new();
    let value = resolve_dotted_key(&table, "remote.url").unwrap();
    assert_eq!(value, "");
}
