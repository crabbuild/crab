use super::*;

#[test]
fn resolves_static_env_credentials_for_selected_provider() {
    for provider in [
        StorageProviderKind::S3,
        StorageProviderKind::Gcs,
        StorageProviderKind::Azure,
    ] {
        let resolver = StaticCredentialResolver::new(provider);
        let resolution = resolver.resolve();

        assert!(matches!(
            resolution.credentials,
            CloudCredentials::StaticEnv { provider: actual } if actual == provider
        ));
    }
}

#[test]
fn exposes_static_provider_lifecycle_contract() {
    let resolver = StaticCredentialResolver::new(StorageProviderKind::S3);

    assert_eq!(resolver.resolved_provider(), StorageProviderKind::S3);
    assert!(!resolver.needs_refresh());
    assert!(resolver.identity().is_none());
}

#[tokio::test]
async fn static_provider_s3_returns_static_env() {
    let provider = StaticProvider::new(StaticAuthConfig {
        storage_provider: StorageProviderKind::S3,
    });
    let creds = provider.resolve("bucket", "prefix", "push").await.unwrap();

    match creds.credentials {
        CloudCredentials::StaticEnv { provider } => {
            assert_eq!(provider, StorageProviderKind::S3);
        }
        _ => panic!("expected StaticEnv variant"),
    }
}

#[tokio::test]
async fn static_provider_gcs_returns_static_env() {
    let provider = StaticProvider::new(StaticAuthConfig {
        storage_provider: StorageProviderKind::Gcs,
    });
    let creds = provider.resolve("bucket", "prefix", "fetch").await.unwrap();

    match creds.credentials {
        CloudCredentials::StaticEnv { provider } => {
            assert_eq!(provider, StorageProviderKind::Gcs);
        }
        _ => panic!("expected StaticEnv variant"),
    }
}

#[tokio::test]
async fn static_provider_azure_returns_static_env() {
    let provider = StaticProvider::new(StaticAuthConfig {
        storage_provider: StorageProviderKind::Azure,
    });
    let creds = provider.resolve("bucket", "prefix", "clone").await.unwrap();

    match creds.credentials {
        CloudCredentials::StaticEnv { provider } => {
            assert_eq!(provider, StorageProviderKind::Azure);
        }
        _ => panic!("expected StaticEnv variant"),
    }
}

#[test]
fn static_provider_never_needs_crab_managed_refresh() {
    let provider = StaticProvider::new(StaticAuthConfig {
        storage_provider: StorageProviderKind::S3,
    });

    assert!(!provider.needs_refresh());
}

#[test]
fn static_provider_has_no_crab_managed_identity() {
    let provider = StaticProvider::new(StaticAuthConfig {
        storage_provider: StorageProviderKind::S3,
    });

    assert!(provider.identity().is_none());
}

#[tokio::test]
async fn static_provider_refresh_returns_same_contract_as_resolve() {
    let provider = StaticProvider::new(StaticAuthConfig {
        storage_provider: StorageProviderKind::Gcs,
    });
    let creds = provider.refresh().await.unwrap();

    match creds.credentials {
        CloudCredentials::StaticEnv { provider } => {
            assert_eq!(provider, StorageProviderKind::Gcs);
        }
        _ => panic!("expected StaticEnv variant"),
    }
}
