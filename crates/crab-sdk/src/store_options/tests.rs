use super::*;

#[cfg(feature = "remote")]
#[test]
fn explicit_gcs_ignores_adc_and_separates_token_cache_scopes() {
    const CHILD: &str = "CRAB_SDK_EXPLICIT_GCS_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let configured = |token| {
            DirectStoreOptions::gcs(GcsOptions::new("bucket", token).unwrap())
                .build()
                .unwrap()
        };
        let (first, first_cache) = configured("first-token");
        let (other, other_cache) = configured("other-token");
        assert_eq!(first.target_identity(), other.target_identity());
        assert_ne!(first_cache, other_cache);
        return;
    }
    // Invalid ADC must not break explicit credentials. Isolate environment
    // configuration from other tests running concurrently in this process.
    let home = tempfile::tempdir().unwrap();
    let adc = home.path().join("invalid-adc.json");
    std::fs::write(&adc, b"invalid credential document").unwrap();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "store_options::tests::explicit_gcs_ignores_adc_and_separates_token_cache_scopes",
            "--nocapture",
        ])
        .env_clear()
        .env(CHILD, "1")
        .env("HOME", home.path())
        .env("GOOGLE_APPLICATION_CREDENTIALS", adc)
        .status()
        .unwrap();
    assert!(status.success());
}

#[cfg(feature = "remote")]
#[test]
fn explicit_credentials_separate_caches_without_changing_transport_identity() {
    let configured = |access, token| {
        DirectStoreOptions::s3(
            S3Options::new("bucket", "us-east-1", access, "secret")
                .unwrap()
                .with_session_token(token)
                .unwrap(),
        )
        .build()
        .unwrap()
    };
    let (first, first_cache) = configured("first-access", "first-session");
    for (access, token) in [
        ("other-access", "first-session"),
        ("first-access", "other-session"),
    ] {
        let (other, other_cache) = configured(access, token);
        assert_eq!(first.target_identity(), other.target_identity());
        assert_ne!(first_cache, other_cache);
    }
}

#[test]
fn cloud_targets_reject_paths_and_urls_before_provider_construction() {
    for name in [
        "",
        ".",
        "..",
        "bucket/repo",
        "bucket\\repo",
        "s3://bucket",
        "user@host",
        "bucket?token=value",
        "bad name",
    ] {
        for options in [
            DirectStoreOptions::s3_from_env(name),
            DirectStoreOptions::gcs_from_env(name),
            DirectStoreOptions::azure_from_env(name, "container"),
            DirectStoreOptions::azure_from_env("account", name),
        ] {
            assert_eq!(
                options.err().unwrap().to_string(),
                "cloud target must contain bare account, bucket or container names"
            );
        }
    }
}

#[cfg(feature = "remote")]
#[test]
fn cloud_selection_uses_owner_transport_identity() {
    const CHILD: &str = "CRAB_SDK_CLOUD_SELECTION_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let targets = [
            DirectStoreOptions::s3_from_env("sdk-fixture"),
            DirectStoreOptions::gcs_from_env("sdk-fixture"),
            DirectStoreOptions::azure_from_env("sdkaccount", "sdk-fixture"),
        ];
        let mut identities = std::collections::HashSet::new();
        for options in targets {
            let (store, namespace) = options.unwrap().build().unwrap();
            assert_eq!(
                namespace,
                blake3::Hash::from(*store.target_identity().unwrap())
                    .to_hex()
                    .to_string()
            );
            assert!(identities.insert(namespace));
        }
        return;
    }
    // Resolve credentials only in an isolated process, never mutate the
    // environment of concurrently running SDK/native fixture tests.
    let home = tempfile::tempdir().unwrap();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "store_options::tests::cloud_selection_uses_owner_transport_identity",
            "--nocapture",
        ])
        .env_clear()
        .env(CHILD, "1")
        .env("HOME", home.path())
        .env("AWS_ACCESS_KEY_ID", "fixture")
        .env("AWS_SECRET_ACCESS_KEY", "fixture")
        .env("AWS_REGION", "us-east-1")
        .env("AZURE_STORAGE_ACCOUNT_KEY", "Zml4dHVyZQ==")
        .status()
        .unwrap();
    assert!(status.success());
}
