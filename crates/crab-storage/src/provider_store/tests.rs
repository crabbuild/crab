use super::*;

#[test]
fn explicit_static_env_region_binds_transport_identity() {
    let first = build_static_env_s3_store("test-bucket", "eu-central-1").unwrap();
    let second = build_static_env_s3_store("test-bucket", "us-west-2").unwrap();
    assert_ne!(first.target_identity(), second.target_identity());
}

#[tokio::test]
async fn disabled_conditional_put_rejects_large_create_without_network() {
    let built = build_s3_object_store(
        "bucket",
        AmazonS3Builder::new()
            .with_bucket_name("bucket")
            .with_access_key_id("test")
            .with_secret_access_key("test")
            .with_region("us-east-1")
            .with_conditional_put(object_store::aws::S3ConditionalPut::Disabled),
        None,
        Some("https://127.0.0.1:9"),
        false,
    )
    .unwrap();
    let result = built
        .inner
        .put_opts(
            &Path::from("large"),
            bytes::Bytes::from(vec![0; 32 * 1024 * 1024]).into(),
            object_store::PutMode::Create.into(),
        )
        .await;
    assert!(matches!(
        result,
        Err(object_store::Error::NotImplemented { .. })
    ));
}

#[test]
fn credential_provider_kind_matches_variant() {
    assert_eq!(
        ObjectStoreCredentials::StaticEnv {
            provider: StorageProviderKind::Gcs,
        }
        .provider_kind(),
        StorageProviderKind::Gcs
    );
    assert_eq!(
        ObjectStoreCredentials::Aws {
            access_key_id: "access".into(),
            secret_access_key: "secret".into(),
            session_token: None,
            region: "us-east-1".into(),
        }
        .provider_kind(),
        StorageProviderKind::S3
    );
    assert_eq!(
        ObjectStoreCredentials::Gcp {
            access_token: "token".into(),
        }
        .provider_kind(),
        StorageProviderKind::Gcs
    );
    assert_eq!(
        ObjectStoreCredentials::Azure {
            account: "account".into(),
            token: AzureAuthorization::Bearer("token".into()),
        }
        .provider_kind(),
        StorageProviderKind::Azure
    );
}

#[test]
fn explicit_s3_credentials_build_signing_store() {
    let built = build_object_store(
        "crab-test-bucket",
        ObjectStoreCredentials::Aws {
            access_key_id: "access".into(),
            secret_access_key: "secret".into(),
            session_token: Some("session".into()),
            region: "us-east-1".into(),
        },
    )
    .expect("static S3 builder does not perform network I/O");

    assert_eq!(built.provider, StorageProviderKind::S3);
    assert!(built.signer.is_some());
}

#[test]
fn aws_checksum_qualification_excludes_custom_s3_endpoints() {
    let credentials = || ObjectStoreCredentials::Aws {
        access_key_id: "access".into(),
        secret_access_key: "secret".into(),
        session_token: None,
        region: "us-east-1".into(),
    };
    let aws = build_object_store_with_endpoint("bucket", credentials(), None)
        .expect("AWS builder construction does not perform network I/O");
    let custom = build_object_store_with_endpoint(
        "bucket",
        credentials(),
        Some("https://objects.example.test"),
    )
    .expect("custom S3 builder construction does not perform network I/O");

    assert_eq!(
        aws.immutable_write_verification,
        ImmutableWriteVerification::Sha256Checksum
    );
    assert_eq!(
        custom.immutable_write_verification,
        ImmutableWriteVerification::ReadbackRequired
    );
}

#[test]
fn explicit_store_propagates_checksum_qualification() {
    let store = build_explicit_store(
        "bucket",
        ObjectStoreCredentials::Aws {
            access_key_id: "access".into(),
            secret_access_key: "secret".into(),
            session_token: None,
            region: "us-east-1".into(),
        },
        None,
        false,
    )
    .expect("AWS builder construction does not perform network I/O");

    assert_eq!(
        store.immutable_write_verification(),
        ImmutableWriteVerification::Sha256Checksum
    );
}

#[test]
fn explicit_store_rejects_environment_credentials() {
    assert!(matches!(
        build_explicit_store(
            "bucket",
            ObjectStoreCredentials::StaticEnv {
                provider: StorageProviderKind::S3
            },
            None,
            false
        ),
        Err(StorageError::InvalidStaticEnvTarget { .. })
    ));
}

#[test]
fn explicit_azure_identity_preserves_account_and_container() {
    let store = build_explicit_store(
        "container",
        ObjectStoreCredentials::Azure {
            account: "account".to_owned(),
            token: AzureAuthorization::Bearer("token".to_owned()),
        },
        None,
        false,
    )
    .unwrap();
    assert_eq!(
        store.bucket_identity(),
        BucketIdentity::new(StorageProviderKind::Azure, "account", "container")
    );
}

#[test]
fn explicit_s3_endpoint_is_part_of_destination_identity() {
    let first = build_object_store_with_endpoint(
        "shared-bucket",
        ObjectStoreCredentials::Aws {
            access_key_id: "access".into(),
            secret_access_key: "secret".into(),
            session_token: None,
            region: "us-east-1".into(),
        },
        Some("https://objects.example.test"),
    )
    .expect("S3 builder construction does not perform network I/O");
    let second = build_object_store_with_endpoint(
        "shared-bucket",
        ObjectStoreCredentials::Aws {
            access_key_id: "access".into(),
            secret_access_key: "secret".into(),
            session_token: None,
            region: "us-east-1".into(),
        },
        Some("https://other.example.test"),
    )
    .expect("S3 builder construction does not perform network I/O");

    assert_ne!(first.multipart_identity, second.multipart_identity);
    let identity = first.multipart_identity.expect("S3 supports multipart");
    assert_eq!(identity.container, "shared-bucket");
    assert!(identity.host.starts_with("endpoint:"));
    assert!(!identity.host.contains("objects.example.test"));
}

#[test]
fn gcs_base_url_and_service_account_config_bind_multipart_identity() {
    let explicit = GoogleCloudStorageBuilder::new()
        .with_config(GoogleConfigKey::BaseUrl, "https://gcs-a.example.test");
    let other_explicit = GoogleCloudStorageBuilder::new()
        .with_config(GoogleConfigKey::BaseUrl, "https://gcs-b.example.test");
    let service_account = GoogleCloudStorageBuilder::new().with_config(
        GoogleConfigKey::ServiceAccountKey,
        r#"{"gcs_base_url":"https://gcs-a.example.test"}"#,
    );

    let (_, explicit) = gcs_multipart_builder(explicit, "bucket").expect("identity");
    let (_, other_explicit) = gcs_multipart_builder(other_explicit, "bucket").expect("identity");
    let (_, service_account) = gcs_multipart_builder(service_account, "bucket").expect("identity");

    assert_ne!(explicit, other_explicit);
    assert_eq!(explicit, service_account);
    assert_eq!(explicit.container, "bucket");
    assert!(explicit.host.starts_with("endpoint:"));
}

#[test]
fn s3_multipart_identity_distinguishes_addressing_mode_and_region() {
    let path_style = AmazonS3Builder::new()
        .with_endpoint("https://objects.example.test")
        .with_region("us-east-1");
    let virtual_hosted = path_style.clone().with_virtual_hosted_style_request(true);
    let other_region = path_style.clone().with_region("us-west-2");
    let identity = s3_multipart_identity(&path_style, "bucket");

    assert_ne!(identity, s3_multipart_identity(&virtual_hosted, "bucket"));
    assert_ne!(identity, s3_multipart_identity(&other_region, "bucket"));
}

#[test]
fn gcs_multipart_pins_endpoint_before_service_account_file_changes() {
    let dir = tempfile::tempdir().expect("temporary directory");
    let path = dir.path().join("service-account.json");
    std::fs::write(&path, r#"{"gcs_base_url":"https://first.example.test"}"#)
        .expect("write original endpoint");
    let builder =
        GoogleCloudStorageBuilder::new().with_service_account_path(path.to_string_lossy());
    let (builder, identity) = gcs_multipart_builder(builder, "bucket").expect("pin endpoint");
    std::fs::write(&path, r#"{"gcs_base_url":"https://second.example.test"}"#)
        .expect("replace credential file");

    assert_eq!(
        builder
            .get_config_value(&GoogleConfigKey::BaseUrl)
            .as_deref(),
        Some("https://first.example.test"),
    );
    assert_eq!(
        gcs_multipart_builder(builder, "bucket")
            .expect("recheck pinned endpoint")
            .1,
        identity,
    );
}

#[test]
fn local_static_env_is_not_cloud_object_store() {
    let result = build_object_store(
        "bucket",
        ObjectStoreCredentials::StaticEnv {
            provider: StorageProviderKind::Local,
        },
    );

    assert!(matches!(
        result,
        Err(StorageError::UnsupportedProvider {
            provider: StorageProviderKind::Local
        })
    ));
}

#[test]
fn static_env_store_is_cloud_only() {
    let result = build_static_env_store("bucket", StorageProviderKind::Local);

    assert!(matches!(
        result,
        Err(StorageError::UnsupportedProvider {
            provider: StorageProviderKind::Local
        })
    ));
}

#[test]
fn static_env_azure_account_container_store_sets_identity() {
    let store = build_static_env_azure_account_container_store("account", "container")
        .expect("Azure builder construction does not perform network I/O");

    assert_eq!(
        store.bucket_identity(),
        BucketIdentity::new(StorageProviderKind::Azure, "account", "container")
    );
}

#[test]
fn static_env_target_azure_account_container_store_sets_identity() {
    let store = build_static_env_target_store(StaticEnvStoreTarget::azure_account_container(
        "account",
        "container",
    ))
    .expect("Azure builder construction does not perform network I/O");

    assert_eq!(
        store.bucket_identity(),
        BucketIdentity::new(StorageProviderKind::Azure, "account", "container")
    );
}

#[test]
fn static_env_target_bucket_rejects_local_provider() {
    let result = build_static_env_target_store(StaticEnvStoreTarget::bucket(
        StorageProviderKind::Local,
        "repo",
    ));

    assert!(matches!(
        result,
        Err(StorageError::UnsupportedProvider {
            provider: StorageProviderKind::Local
        })
    ));
}

#[test]
fn static_env_target_selection_uses_crab_provider_for_crab_url_parts() {
    let selection = static_env_target_selection(
        StaticEnvStoreUrlParts {
            provider: StorageProviderKind::S3,
            form: StaticEnvStoreUrlForm::Crab,
            bucket: "bucket",
            prefix: "org/repo",
        },
        Some(StorageProviderKind::Gcs),
        "fallback/repo",
    )
    .expect("selection");

    assert_eq!(
        selection,
        StaticEnvStoreTargetSelection {
            target: StaticEnvStoreTarget::bucket(StorageProviderKind::Gcs, "bucket"),
            repo_prefix: "org/repo".into(),
        }
    );
}

#[test]
fn static_env_target_selection_for_provider_allows_crab_url_parts() {
    let selection = static_env_target_selection_for_provider(
        StaticEnvStoreUrlParts {
            provider: StorageProviderKind::S3,
            form: StaticEnvStoreUrlForm::Crab,
            bucket: "bucket",
            prefix: "org/repo",
        },
        StorageProviderKind::Azure,
        "fallback/repo",
    )
    .expect("selection");

    assert_eq!(
        selection,
        StaticEnvStoreTargetSelection {
            target: StaticEnvStoreTarget::bucket(StorageProviderKind::Azure, "bucket"),
            repo_prefix: "org/repo".into(),
        }
    );
}

#[test]
fn static_env_target_selection_for_provider_rejects_raw_provider_mismatch() {
    let result = static_env_target_selection_for_provider(
        StaticEnvStoreUrlParts {
            provider: StorageProviderKind::S3,
            form: StaticEnvStoreUrlForm::Raw,
            bucket: "bucket",
            prefix: "org/repo",
        },
        StorageProviderKind::Gcs,
        "fallback/repo",
    );

    assert!(matches!(
        result,
        Err(StorageError::StaticEnvProviderMismatch {
            expected: StorageProviderKind::Gcs,
            actual: StorageProviderKind::S3,
            bucket,
        }) if bucket == "bucket"
    ));
}

#[test]
fn static_env_target_selection_strips_raw_azure_container_from_repo_prefix() {
    let selection = static_env_target_selection(
        StaticEnvStoreUrlParts {
            provider: StorageProviderKind::Azure,
            form: StaticEnvStoreUrlForm::Raw,
            bucket: "account",
            prefix: "Container/org/repo",
        },
        None,
        "primary/repo",
    )
    .expect("selection");

    assert_eq!(
        selection,
        StaticEnvStoreTargetSelection {
            target: StaticEnvStoreTarget::azure_account_container("account", "container"),
            repo_prefix: "org/repo".into(),
        }
    );
}

#[test]
fn static_env_target_selection_uses_default_repo_prefix_for_container_root() {
    let selection = static_env_target_selection(
        StaticEnvStoreUrlParts {
            provider: StorageProviderKind::Azure,
            form: StaticEnvStoreUrlForm::Raw,
            bucket: "account",
            prefix: "container",
        },
        None,
        "primary/repo",
    )
    .expect("selection");

    assert_eq!(selection.repo_prefix, "primary/repo");
    assert_eq!(
        selection.target,
        StaticEnvStoreTarget::azure_account_container("account", "container")
    );
}

#[test]
fn static_env_target_selection_rejects_raw_azure_without_container() {
    let result = static_env_target_selection(
        StaticEnvStoreUrlParts {
            provider: StorageProviderKind::Azure,
            form: StaticEnvStoreUrlForm::Raw,
            bucket: "account",
            prefix: "",
        },
        None,
        "primary/repo",
    );

    assert!(matches!(
        result,
        Err(StorageError::InvalidStaticEnvTarget { .. })
    ));
}

#[test]
fn static_env_provider_defaults_to_s3_for_missing_or_empty() {
    assert_eq!(
        resolve_static_env_provider_value(None).unwrap(),
        StorageProviderKind::S3
    );
    assert_eq!(
        resolve_static_env_provider_value(Some(" ")).unwrap(),
        StorageProviderKind::S3
    );
}

#[test]
fn static_env_provider_rejects_invalid_explicit_values() {
    for value in ["dropbox", "auto", "file"] {
        assert!(matches!(
            resolve_static_env_provider_value(Some(value)),
            Err(StorageError::InvalidStaticEnvTarget { .. })
        ));
    }
}

#[test]
fn static_env_provider_parses_cloud_aliases() {
    for alias in ["aws", "s3"] {
        assert_eq!(
            resolve_static_env_provider_value(Some(alias)).unwrap(),
            StorageProviderKind::S3
        );
    }
    for alias in ["gcp", "gcs", "gs", "google"] {
        assert_eq!(
            resolve_static_env_provider_value(Some(alias)).unwrap(),
            StorageProviderKind::Gcs
        );
    }
    for alias in ["azure", "az", "abs"] {
        assert_eq!(
            resolve_static_env_provider_value(Some(alias)).unwrap(),
            StorageProviderKind::Azure
        );
    }
}

#[test]
fn url_object_store_applies_url_prefix_to_paths() {
    let store = Arc::new(object_store::memory::InMemory::new());
    let prefixed = UrlObjectStore::new(store.clone(), Path::from("base/prefix"));
    let unprefixed = UrlObjectStore::new(store, Path::default());

    assert_eq!(
        prefixed.path(&Path::from("repo/object")).as_ref(),
        "base/prefix/repo/object"
    );
    assert_eq!(prefixed.path(&Path::default()).as_ref(), "base/prefix");
    assert_eq!(
        unprefixed.path(&Path::from("repo/object")).as_ref(),
        "repo/object"
    );
}

#[test]
fn invalid_url_object_store_reports_url_parse_error() {
    let result = build_url_object_store("not a url");

    assert!(matches!(
        result,
        Err(StorageError::InvalidObjectStoreUrl { .. })
    ));
}

#[test]
fn normalize_env_option_key_lowercases_provider_vars_for_parse_url_opts() {
    assert_eq!(
        normalize_env_option_key("AWS_ACCESS_KEY_ID").as_deref(),
        Some("aws_access_key_id")
    );
    assert_eq!(
        normalize_env_option_key("AWS_SECRET_ACCESS_KEY").as_deref(),
        Some("aws_secret_access_key")
    );
    assert_eq!(
        normalize_env_option_key("AWS_ENDPOINT_URL").as_deref(),
        Some("aws_endpoint_url")
    );
    assert_eq!(
        normalize_env_option_key("AWS_VIRTUAL_HOSTED_STYLE_REQUEST").as_deref(),
        Some("aws_virtual_hosted_style_request")
    );
    assert_eq!(normalize_env_option_key("aws_access_key_id"), None);
}
