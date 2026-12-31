use super::*;
use crate::core::config::{AuthConfig, AuthProvider, Config, StorageProvider};
use crate::storage::StoreLayout;
use crab_types::storage::StorageProviderKind;
use object_store::memory::InMemory;
use std::sync::{LazyLock, Mutex, MutexGuard};

static ENV_MUTEX: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

#[test]
fn replica_cdn_rejects_changed_target_or_view() {
    let selected = crab_storage::Store::new(Arc::new(InMemory::new()))
        .with_target_identity([1; 32])
        .with_native_cdn_origin(Some("gs://replica-bucket".to_owned()));
    validate_replica_cdn_authority(&selected, &selected).unwrap();

    let view = format!(
        "org/repo/acl-views/v2/{}/7-{}",
        "1".repeat(64),
        "2".repeat(64)
    );
    let scoped = selected.clone().with_storage_scope(StorageScope {
        global_prefix: format!("{view}/.crab"),
        repo_prefix: view,
        source_repo: "org/repo".into(),
        scope_hash: "1".repeat(64),
    });
    for other in [
        scoped,
        selected.clone().with_target_identity([2; 32]),
        selected
            .clone()
            .with_native_cdn_origin(Some("s3://replica-bucket".into())),
    ] {
        assert!(matches!(
            validate_replica_cdn_authority(&selected, &other),
            Err(CrabError::AuthFailed { .. })
        ));
    }
}

#[tokio::test]
async fn direct_repository_cancellation_precedes_profile_and_credentials() {
    let cancel = CancellationToken::new();
    cancel.cancel();
    let url = crab_git::CrabUrl {
        bucket: "crab.build".into(),
        repo_path: "team/models".into(),
    };
    let error = build_repository_url_store(&Config::default(), url, "results", &cancel)
        .await
        .err()
        .unwrap();
    assert!(matches!(error, CrabError::Cancelled));
}

#[tokio::test]
async fn repository_validation_requires_v2_root_without_creating_state() {
    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store.clone(), "org/repo".to_owned());

    let error = validate_repository_store(&store, "org/repo", "crab://bucket/org/repo")
        .await
        .expect_err("root-less repository must fail closed");

    assert!(matches!(
        error,
        CrabError::RepositoryNotInitialized { ref url }
            if url == "crab://bucket/org/repo"
    ));
    assert!(store.head(&router.manifest_path()).await.is_err());
    assert!(store.head(&router.layout_descriptor_path()).await.is_err());
}

#[tokio::test]
async fn repository_validation_accepts_initialized_protocol_v2_root() {
    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store.clone(), "org/repo".to_owned());
    let layout = crab_storage::StoreLayout::with_global_prefix(
        store.as_storage().clone(),
        router.repo_prefix().to_owned(),
        router.global_prefix().to_owned(),
    );
    crab_write::capsule_protocol::initialize(&layout, &"1".repeat(64), "refs/heads/main")
        .await
        .expect("initialize protocol-v2 root");

    validate_repository_store(&store, "org/repo", "crab://bucket/org/repo")
        .await
        .expect("protocol-v2 root should open");
}

#[tokio::test]
async fn repository_read_admission_rejects_pack_v1() {
    let v1_store = Store::new(Arc::new(InMemory::new()));
    let v1_router = StoreLayout::new(v1_store.clone(), "org/v1".to_owned());
    let v1_layout = crab_storage::StoreLayout::with_global_prefix(
        v1_store.as_storage().clone(),
        v1_router.repo_prefix().to_owned(),
        v1_router.global_prefix().to_owned(),
    );
    // Seed valid legacy authority so refusal cannot pass on malformed junk.
    crab_metadata::layout_descriptor::ensure_canonical_layout(v1_store.as_storage(), &v1_layout)
        .await
        .unwrap();
    let manifest = crab_metadata::manifests::Manifest::default_for_repo("refs/heads/main");
    crab_metadata::manifest_store::create_manifest(v1_store.as_storage(), &v1_layout, &manifest)
        .await
        .unwrap();
    assert!(matches!(
        open_repository_root(&v1_store, "org/v1", "crab://bucket/org/v1").await,
        Err(CrabError::RepositoryNotInitialized { .. })
    ));
}

#[tokio::test]
async fn repository_read_admission_opens_capsule_without_a_v1_descriptor() {
    let v2_store = Store::new(Arc::new(InMemory::new()));
    let v2_router = StoreLayout::new(v2_store.clone(), "org/v2".to_owned());
    let v2_layout = crab_storage::StoreLayout::with_global_prefix(
        v2_store.as_storage().clone(),
        v2_router.repo_prefix().to_owned(),
        v2_router.global_prefix().to_owned(),
    );
    crab_write::capsule_protocol::initialize(&v2_layout, &"2".repeat(64), "refs/heads/main")
        .await
        .expect("initialize protocol-v2 repository");
    let root = open_repository_root(&v2_store, "org/v2", "crab://bucket/org/v2")
        .await
        .expect("open protocol-v2 repository");
    assert_eq!(root.record().root().generation(), 0);
    assert!(
        v2_store
            .head(&v2_router.layout_descriptor_path())
            .await
            .is_err(),
        "v2 admission must not require or create the legacy layout descriptor"
    );
}

#[tokio::test]
async fn repository_read_admission_rejects_an_unowned_prefix() {
    let store = Store::new(Arc::new(InMemory::new()));

    let error = open_repository_root(&store, "org/missing", "crab://bucket/org/missing")
        .await
        .expect_err("unowned prefix must fail closed");

    assert!(matches!(
        error,
        CrabError::RepositoryNotInitialized { ref url }
            if url == "crab://bucket/org/missing"
    ));
}

/// Helper: build a `Config` with the given auth provider and storage provider.
fn config_with(provider: AuthProvider, storage: StorageProvider) -> Config {
    Config {
        auth: AuthConfig {
            provider,
            storage_provider: storage,
            ..Default::default()
        },
        ..Default::default()
    }
}

/// Helper: build a `Config` with full OIDC fields populated so that
/// cloud-specific providers can construct without missing-field errors.
fn oidc_config(provider: AuthProvider) -> Config {
    let mut cfg = Config::default();
    cfg.auth.provider = provider;
    cfg.auth.issuer_url = Some("https://idp.example.com".into());
    cfg.auth.client_id = Some("crab-cli".into());
    cfg.auth.auth_endpoint = Some("https://vend.example.com/v1/creds".into());
    cfg.auth.aws.role_arn = Some("arn:aws:iam::123456789012:role/test".into());
    cfg.auth.gcp.workload_identity_pool =
        Some("projects/123/locations/global/workloadIdentityPools/pool/providers/idp".into());
    cfg.auth.gcp.service_account = Some("sa@proj.iam.gserviceaccount.com".into());
    cfg.auth.azure.tenant_id = Some("00000000-0000-0000-0000-000000000000".into());
    cfg
}

// --- create_provider dispatch tests ---

#[test]
fn create_provider_static_succeeds() {
    let cfg = config_with(AuthProvider::Static, StorageProvider::S3);
    let provider = create_provider(&cfg).unwrap();
    assert!(provider.identity().is_none());
    assert!(!provider.needs_refresh());
}

#[test]
fn create_provider_none_succeeds() {
    let cfg = config_with(AuthProvider::None, StorageProvider::Auto);
    let provider = create_provider(&cfg).unwrap();
    assert!(provider.identity().is_none());
}

#[test]
fn create_provider_aws_oidc_missing_role_arn_fails() {
    let mut cfg = Config::default();
    cfg.auth.provider = AuthProvider::AwsOidc;
    cfg.auth.issuer_url = Some("https://idp.example.com".into());
    cfg.auth.client_id = Some("cli".into());
    // role_arn is None — should fail
    let result = create_provider(&cfg);
    assert!(result.is_err(), "missing role_arn should fail");
    let err = result.err().unwrap();
    assert!(
        matches!(err, CrabError::Configuration { ref key, .. } if key.contains("role_arn")),
        "expected Configuration error about role_arn, got {err:?}"
    );
}

#[test]
fn create_provider_aws_oidc_with_all_fields_succeeds() {
    let cfg = oidc_config(AuthProvider::AwsOidc);
    let provider = create_provider(&cfg).unwrap();
    // AWS OIDC provider has no identity until tokens are resolved.
    assert!(provider.identity().is_none());
}

#[test]
fn aws_oidc_config_prefers_configured_region_over_env() {
    let _guard = EnvGuard::set("AWS_REGION", Some("eu-west-1"));
    let mut cfg = oidc_config(AuthProvider::AwsOidc);
    cfg.auth.aws.region = Some("ap-southeast-1".into());

    let auth_config = aws_oidc_config(&cfg.auth).unwrap();

    assert_eq!(auth_config.region, "ap-southeast-1");
}

#[test]
fn aws_oidc_config_uses_env_region_then_default() {
    let _guard = EnvGuard::set("AWS_REGION", Some("eu-central-1"));
    let cfg = oidc_config(AuthProvider::AwsOidc);

    let auth_config = aws_oidc_config(&cfg.auth).unwrap();

    assert_eq!(auth_config.region, "eu-central-1");

    _guard.update(None);

    let auth_config = aws_oidc_config(&cfg.auth).unwrap();

    assert_eq!(auth_config.region, "us-east-1");
}

#[test]
fn create_provider_gcp_missing_pool_fails() {
    let mut cfg = Config::default();
    cfg.auth.provider = AuthProvider::GcpWorkloadIdentity;
    cfg.auth.issuer_url = Some("https://idp.example.com".into());
    cfg.auth.client_id = Some("cli".into());
    cfg.auth.gcp.service_account = Some("sa@proj.iam.gserviceaccount.com".into());
    // workload_identity_pool is None — should fail
    let result = create_provider(&cfg);
    assert!(result.is_err(), "missing pool should fail");
    let err = result.err().unwrap();
    assert!(
        matches!(err, CrabError::Configuration { ref key, .. } if key.contains("workload_identity_pool")),
        "expected Configuration error about workload_identity_pool, got {err:?}"
    );
}

#[test]
fn create_provider_gcp_with_all_fields_succeeds() {
    let cfg = oidc_config(AuthProvider::GcpWorkloadIdentity);
    let provider = create_provider(&cfg).unwrap();
    assert!(provider.identity().is_none());
}

#[test]
fn gcp_workload_identity_config_requires_service_account() {
    let mut cfg = oidc_config(AuthProvider::GcpWorkloadIdentity);
    cfg.auth.gcp.service_account = None;

    let err = gcp_workload_identity_config(&cfg.auth).unwrap_err();

    assert!(
        matches!(err, CrabError::Configuration { ref key, .. } if key.contains("service_account")),
        "expected Configuration error about service_account, got {err:?}"
    );
}

#[test]
fn gcp_workload_identity_config_requires_issuer_url() {
    let mut cfg = oidc_config(AuthProvider::GcpWorkloadIdentity);
    cfg.auth.issuer_url = None;

    let err = gcp_workload_identity_config(&cfg.auth).unwrap_err();

    assert!(
        matches!(err, CrabError::Configuration { ref key, .. } if key.contains("issuer_url")),
        "expected Configuration error about issuer_url, got {err:?}"
    );
}

#[test]
fn gcp_workload_identity_config_requires_client_id() {
    let mut cfg = oidc_config(AuthProvider::GcpWorkloadIdentity);
    cfg.auth.client_id = None;

    let err = gcp_workload_identity_config(&cfg.auth).unwrap_err();

    assert!(
        matches!(err, CrabError::Configuration { ref key, .. } if key.contains("client_id")),
        "expected Configuration error about client_id, got {err:?}"
    );
}

#[test]
fn create_provider_azure_missing_tenant_fails() {
    let mut cfg = Config::default();
    cfg.auth.provider = AuthProvider::AzureEntra;
    cfg.auth.issuer_url = Some("https://idp.example.com".into());
    cfg.auth.client_id = Some("cli".into());
    // tenant_id is None — should fail
    let result = create_provider(&cfg);
    assert!(result.is_err(), "missing tenant_id should fail");
    let err = result.err().unwrap();
    assert!(
        matches!(err, CrabError::Configuration { ref key, .. } if key.contains("tenant_id")),
        "expected Configuration error about tenant_id, got {err:?}"
    );
}

#[test]
fn create_provider_azure_with_all_fields_succeeds() {
    let cfg = oidc_config(AuthProvider::AzureEntra);
    let provider = create_provider(&cfg).unwrap();
    assert!(provider.identity().is_none());
}

#[test]
fn azure_entra_config_requires_issuer_url() {
    let mut cfg = oidc_config(AuthProvider::AzureEntra);
    cfg.auth.issuer_url = None;

    let err = azure_entra_config(&cfg.auth).unwrap_err();

    assert!(
        matches!(err, CrabError::Configuration { ref key, .. } if key.contains("issuer_url")),
        "expected Configuration error about issuer_url, got {err:?}"
    );
}

#[test]
fn azure_entra_config_requires_client_id() {
    let mut cfg = oidc_config(AuthProvider::AzureEntra);
    cfg.auth.client_id = None;

    let err = azure_entra_config(&cfg.auth).unwrap_err();

    assert!(
        matches!(err, CrabError::Configuration { ref key, .. } if key.contains("client_id")),
        "expected Configuration error about client_id, got {err:?}"
    );
}

#[test]
fn azure_entra_config_preserves_optional_endpoint_and_account() {
    let mut cfg = oidc_config(AuthProvider::AzureEntra);
    cfg.auth.auth_endpoint = Some("https://crab-auth.example.com/v1/azure".into());
    cfg.auth.azure.storage_account = Some("acct".into());

    let auth_config = azure_entra_config(&cfg.auth).unwrap();

    assert_eq!(
        auth_config.auth_endpoint.as_deref(),
        Some("https://crab-auth.example.com/v1/azure")
    );
    assert_eq!(auth_config.storage_account.as_deref(), Some("acct"));
}

#[test]
fn create_provider_crab_auth_missing_endpoint_fails() {
    let mut cfg = Config::default();
    cfg.auth.provider = AuthProvider::CrabAuth;
    cfg.auth.issuer_url = Some("https://idp.example.com".into());
    cfg.auth.client_id = Some("cli".into());
    // auth_endpoint is None — should fail
    let result = create_provider(&cfg);
    assert!(result.is_err(), "missing auth_endpoint should fail");
    let err = result.err().unwrap();
    assert!(
        matches!(err, CrabError::Configuration { ref key, .. } if key.contains("auth_endpoint")),
        "expected Configuration error about auth_endpoint, got {err:?}"
    );
}

#[test]
fn create_provider_crab_auth_with_all_fields_succeeds() {
    let cfg = oidc_config(AuthProvider::CrabAuth);
    let provider = create_provider(&cfg).unwrap();
    assert!(provider.identity().is_none());
}

// --- StaticProvider resolved storage provider tests ---

#[tokio::test]
async fn static_provider_resolves_s3() {
    let cfg = config_with(AuthProvider::Static, StorageProvider::S3);
    let provider = create_provider(&cfg).unwrap();
    let creds = provider.resolve("bucket", "prefix", "fetch").await.unwrap();
    match creds.credentials {
        CloudCredentials::StaticEnv { provider } => {
            assert_eq!(provider, StorageProviderKind::S3);
        }
        _ => panic!("expected StaticEnv, got {creds:?}"),
    }
}

#[tokio::test]
async fn static_provider_resolves_gcs() {
    let cfg = config_with(AuthProvider::Static, StorageProvider::Gcs);
    let provider = create_provider(&cfg).unwrap();
    let creds = provider.resolve("bucket", "prefix", "push").await.unwrap();
    match creds.credentials {
        CloudCredentials::StaticEnv { provider } => {
            assert_eq!(provider, StorageProviderKind::Gcs);
        }
        _ => panic!("expected StaticEnv, got {creds:?}"),
    }
}

#[tokio::test]
async fn static_provider_resolves_azure() {
    let cfg = config_with(AuthProvider::Static, StorageProvider::Azure);
    let provider = create_provider(&cfg).unwrap();
    let creds = provider.resolve("bucket", "prefix", "clone").await.unwrap();
    match creds.credentials {
        CloudCredentials::StaticEnv { provider } => {
            assert_eq!(provider, StorageProviderKind::Azure);
        }
        _ => panic!("expected StaticEnv, got {creds:?}"),
    }
}

// Env-var-dependent Auto tests are combined into a single serial
// test to avoid races with other threads mutating the same var.
#[tokio::test]
async fn static_provider_auto_env_detection() {
    // Sub-test 1: no env var → defaults to S3.
    let _guard = EnvGuard::set("CRAB_STORAGE_PROVIDER", None);
    let cfg = config_with(AuthProvider::Static, StorageProvider::Auto);
    let provider = create_provider(&cfg).unwrap();
    let creds = provider.resolve("bucket", "prefix", "fetch").await.unwrap();
    match creds.credentials {
        CloudCredentials::StaticEnv { provider } => {
            assert_eq!(
                provider,
                StorageProviderKind::S3,
                "Auto with no env should default to S3"
            );
        }
        _ => panic!("expected StaticEnv S3, got {creds:?}"),
    }

    // Sub-test 2: env var set to "gcs" → resolves to Gcs.
    _guard.update(Some("gcs"));
    let cfg = config_with(AuthProvider::Static, StorageProvider::Auto);
    let provider = create_provider(&cfg).unwrap();
    let creds = provider.resolve("bucket", "prefix", "fetch").await.unwrap();
    match creds.credentials {
        CloudCredentials::StaticEnv { provider } => {
            assert_eq!(
                provider,
                StorageProviderKind::Gcs,
                "Auto with CRAB_STORAGE_PROVIDER=gcs should resolve to Gcs"
            );
        }
        _ => panic!("expected StaticEnv Gcs, got {creds:?}"),
    }

    // Sub-test 3: explicit invalid env values fail closed.
    _guard.update(Some("auto"));
    let cfg = config_with(AuthProvider::Static, StorageProvider::Auto);
    assert!(matches!(
        create_provider(&cfg),
        Err(CrabError::Configuration { .. })
    ));
}

#[cfg(feature = "tier-s3")]
#[test]
fn aws_sdk_store_selection_uses_resolved_static_provider() {
    let _guard = EnvGuard::set_many(&[
        ("CRAB_STORAGE_PROVIDER", None),
        ("AWS_ENDPOINT_URL_S3", None),
        ("AWS_ENDPOINT_URL", None),
    ]);
    let auto = config_with(AuthProvider::Static, StorageProvider::Auto);
    assert!(should_build_aws_sdk_store(&auto).unwrap());

    _guard.update(Some("gcs"));
    assert!(!should_build_aws_sdk_store(&auto).unwrap());

    let s3 = config_with(AuthProvider::Static, StorageProvider::S3);
    assert!(should_build_aws_sdk_store(&s3).unwrap());

    let no_auth = config_with(AuthProvider::None, StorageProvider::S3);
    assert!(!should_build_aws_sdk_store(&no_auth).unwrap());
}

#[cfg(feature = "tier-s3")]
#[test]
fn aws_sdk_store_selection_uses_native_adapter_for_custom_endpoints() {
    let _guard = EnvGuard::set_many(&[
        ("CRAB_STORAGE_PROVIDER", None),
        ("AWS_ENDPOINT_URL_S3", Some("http://127.0.0.1:9000")),
        ("AWS_ENDPOINT_URL", None),
    ]);
    let config = config_with(AuthProvider::Static, StorageProvider::S3);

    assert!(!should_build_aws_sdk_store(&config).unwrap());
}

// --- Env var guard for test isolation ---

/// RAII guard that sets/unsets an env var and restores the original value.
struct EnvGuard {
    _lock: MutexGuard<'static, ()>,
    entries: Vec<(&'static str, Option<String>)>,
}

impl EnvGuard {
    fn set(key: &'static str, value: Option<&str>) -> Self {
        Self::set_many(&[(key, value)])
    }

    fn set_many(entries: &[(&'static str, Option<&str>)]) -> Self {
        let lock = ENV_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        let entries = entries
            .iter()
            .map(|(key, value)| {
                let original = std::env::var(key).ok();
                // SAFETY: process-wide env mutation is serialized by ENV_MUTEX.
                unsafe {
                    match value {
                        Some(v) => std::env::set_var(key, v),
                        None => std::env::remove_var(key),
                    }
                }
                (*key, original)
            })
            .collect();
        Self {
            _lock: lock,
            entries,
        }
    }

    fn update(&self, value: Option<&str>) {
        let Some((key, _)) = self.entries.first() else {
            return;
        };
        // SAFETY: process-wide env mutation is serialized by ENV_MUTEX.
        unsafe {
            match value {
                Some(v) => std::env::set_var(key, v),
                None => std::env::remove_var(key),
            }
        }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (key, original) in &self.entries {
            // SAFETY: see EnvGuard::set_many.
            unsafe {
                match original {
                    Some(v) => std::env::set_var(key, v),
                    None => std::env::remove_var(key),
                }
            }
        }
    }
}
