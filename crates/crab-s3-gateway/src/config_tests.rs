use super::*;

fn valid_config(secret_key_file: PathBuf) -> Config {
    Config {
        listen: "127.0.0.1:8080".parse().unwrap(),
        management_listen: "127.0.0.1:8081".parse().unwrap(),
        endpoint_domain: None,
        region: default_region(),
        max_in_flight_requests: default_max_in_flight_requests(),
        cache: LocalCacheConfig {
            directory: std::env::temp_dir().join("crab-s3-gateway-test-cache"),
            max_bytes: 128 * 1024 * 1024,
        },
        credentials: vec![CredentialConfig {
            access_key: "test-access-key".to_owned(),
            secret_key_file,
            session_token_file: None,
            expires_at: None,
            principal: "test-principal".to_owned(),
        }],
        repositories: vec![RepositoryConfig {
            #[cfg(feature = "provider-cdn")]
            cdn: None,
            name: "test-repository".to_owned(),
            provider: StorageProviderKind::S3,
            bucket: "test-storage".to_owned(),
            prefix: "repositories/test".to_owned(),
            default_branch: default_branch(),
            members: vec![RepositoryMember {
                principal: "test-principal".to_owned(),
                access: RepositoryAccess::Write,
            }],
            protected_branches: Vec::new(),
            git_blob_max_bytes: default_git_blob_max_bytes(),
            max_active_multipart_uploads: default_max_active_multipart_uploads(),
            multipart_staging_bytes_per_upload: default_multipart_staging_bytes_per_upload(),
            multipart_upload_ttl_seconds: default_multipart_upload_ttl_seconds(),
        }],
    }
}

#[test]
fn logical_bucket_names_follow_the_frozen_profile() {
    for value in ["abc", "a-b.c9", &format!("a{}z", "b".repeat(61))] {
        assert!(valid_bucket_name(value));
    }
    for value in ["ab", "UPPER", "-abc", "abc-", "a..b", "a_b"] {
        assert!(!valid_bucket_name(value));
    }
}

#[test]
fn request_budget_rejects_unsafe_extremes() {
    let secret = tempfile::NamedTempFile::new().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;

        std::fs::set_permissions(secret.path(), std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let mut config = valid_config(secret.path().to_owned());
    for value in [8, 32, 4096] {
        config.max_in_flight_requests = value;
        config.validate().unwrap();
    }
    for value in [0, 7, 4097, usize::MAX] {
        config.max_in_flight_requests = value;
        assert!(config.validate().is_err());
    }
}

#[test]
fn management_listener_must_be_separate() {
    let secret = tempfile::NamedTempFile::new().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;

        std::fs::set_permissions(secret.path(), std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let mut config = valid_config(secret.path().to_owned());
    config.management_listen = config.listen;
    assert!(config.validate().is_err());
}

#[test]
fn physical_placements_reject_equivalent_object_store_prefixes() {
    let secret = tempfile::NamedTempFile::new().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;

        std::fs::set_permissions(secret.path(), std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let mut config = valid_config(secret.path().to_owned());
    config.repositories[0].prefix = "repositories//test".to_owned();
    let mut equivalent = config.repositories[0].clone();
    equivalent.name = "other-repository".to_owned();
    equivalent.prefix = "repositories/test".to_owned();
    config.repositories.push(equivalent);

    assert!(config.validate().is_err());
}

#[test]
fn local_cache_requires_explicit_bounded_absolute_placement() {
    let secret = tempfile::NamedTempFile::new().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;

        std::fs::set_permissions(secret.path(), std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let mut config = valid_config(secret.path().to_owned());
    config.cache.directory = PathBuf::from("relative-cache");
    let relative = config.validate();
    config.cache.directory = std::env::temp_dir().join("crab-s3-gateway-test-cache");
    config.cache.max_bytes = MIN_CACHE_BYTES - 1;
    let undersized = config.validate();
    config.cache.max_bytes = MAX_CACHE_BYTES + 1;
    let oversized = config.validate();

    assert!(relative.is_err() && undersized.is_err() && oversized.is_err());
}

#[test]
fn multipart_capacity_rejects_unbounded_or_invalid_policy() {
    let secret = tempfile::NamedTempFile::new().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;

        std::fs::set_permissions(secret.path(), std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let mut config = valid_config(secret.path().to_owned());
    config.repositories[0].max_active_multipart_uploads = 0;
    let no_sessions = config.validate();
    config.repositories[0].max_active_multipart_uploads = 1;
    config.repositories[0].multipart_staging_bytes_per_upload = 5 * 1024 * 1024 - 1;
    let undersized_staging = config.validate();
    config.repositories[0].multipart_staging_bytes_per_upload = 5 * 1024 * 1024;
    config.repositories[0].multipart_upload_ttl_seconds = 0;
    let no_expiry = config.validate();

    assert!(no_sessions.is_err() && undersized_staging.is_err() && no_expiry.is_err());
}

#[test]
fn repository_git_blob_limit_defaults_and_accepts_an_override() {
    for (override_line, expected) in [
        ("", 1024 * 1024),
        ("git_blob_max_bytes = 2097152", 2 * 1024 * 1024),
    ] {
        let config: RepositoryConfig = toml::from_str(&format!(
            "name = 'test-repository'\nbucket = 'test-storage'\nprefix = 'repositories/test'\n{override_line}"
        ))
        .unwrap();
        assert_eq!(config.git_blob_max_bytes, expected);
    }
}

#[test]
fn git_blob_limit_rejects_unsafe_values() {
    let secret = tempfile::NamedTempFile::new().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;

        std::fs::set_permissions(secret.path(), std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let mut config = valid_config(secret.path().to_owned());
    for value in [
        1,
        DEFAULT_GIT_BLOB_MAX_BYTES,
        MAX_CONFIGURABLE_GIT_BLOB_BYTES,
    ] {
        config.repositories[0].git_blob_max_bytes = value;
        config.validate().unwrap();
    }
    for value in [0, MAX_CONFIGURABLE_GIT_BLOB_BYTES + 1] {
        config.repositories[0].git_blob_max_bytes = value;
        assert!(config.validate().is_err());
    }
}

#[cfg(unix)]
#[test]
fn credential_secret_accepts_owner_only_access() {
    assert!(secret_permissions_are_private(0o600, 10, 20));
}

#[cfg(unix)]
#[test]
fn credential_secret_accepts_read_access_by_process_group() {
    assert!(secret_permissions_are_private(0o440, 20, 20));
}

#[cfg(unix)]
#[test]
fn credential_secret_rejects_broader_access() {
    let insecure = [
        secret_permissions_are_private(0o440, 10, 20),
        secret_permissions_are_private(0o460, 20, 20),
        secret_permissions_are_private(0o444, 20, 20),
    ];
    assert!(insecure.into_iter().all(|accepted| !accepted));
}

#[test]
fn temporary_credentials_require_token_and_expiry_together() {
    let secret = tempfile::NamedTempFile::new().unwrap();
    let token = tempfile::NamedTempFile::new().unwrap();
    #[cfg(unix)]
    for path in [secret.path(), token.path()] {
        use std::os::unix::fs::PermissionsExt as _;

        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let mut config = valid_config(secret.path().to_owned());
    config.credentials[0].session_token_file = Some(token.path().to_owned());
    assert!(config.validate().is_err());
    config.credentials[0].expires_at = Some(time::OffsetDateTime::now_utc());
    config.validate().unwrap();
    config.credentials[0].session_token_file = None;
    assert!(config.validate().is_err());
}
