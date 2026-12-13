use super::*;
use crate::{
    Client, RepositoryLocator,
    storage::{AzureOptions, DirectStoreOptions, GcsOptions, S3Options},
};
use object_store::path::Path as ObjectPath;

#[tokio::test]
async fn native_read_binding_is_exact_for_each_provider_and_origin_only_for_mutations() {
    let targets = [
        (
            DirectStoreOptions::s3(
                S3Options::new("models", "us-east-1", "test-id", "test-key").unwrap(),
            ),
            "s3://models",
            "s3://approved-export",
        ),
        (
            DirectStoreOptions::gcs(GcsOptions::new("models", "test-token").unwrap()),
            "gs://models",
            "gs://approved-export",
        ),
        (
            DirectStoreOptions::azure(
                AzureOptions::bearer("sdkfixture", "models", "test-token").unwrap(),
            ),
            "https://sdkfixture.blob.core.windows.net/models",
            "https://sdkexport.blob.core.windows.net/models",
        ),
    ];
    let repo = RepositoryLocator::new("org/repo").unwrap();
    let sibling = RepositoryLocator::new("org/repository").unwrap();
    let cancel = CancellationToken::new();
    let hash = "a".repeat(64);
    let relative = format!("v2/history/aa/{hash}");
    let path = ObjectPath::from(format!("org/repo/{relative}"));
    let sibling_path = ObjectPath::from(format!("org/repository/v2/history/aa/{hash}"));
    let global = ObjectPath::from(format!(".crab/xorbs/aa/{hash}"));
    for (store, origin, export) in targets {
        let directory = tempfile::tempdir().unwrap();
        let publication = crab_storage::cdn::write_publication_fixture(
            directory.path().join("receipt.json"),
            origin,
            export,
            "org/repo",
            "https://downloads.example.com",
            &relative,
            6,
        )
        .unwrap();
        let options = DirectCdnOptions::public_export(
            origin,
            "org/repo",
            export,
            "https://downloads.example.com/",
            Some(publication),
        )
        .unwrap();
        let client = Client::builder()
            .direct_store(store)
            .direct_cdn(options.clone())
            .build()
            .unwrap();
        let mut selected = client.0.resolve_repository(&repo, &cancel).await.unwrap();
        assert_eq!(selected.store.native_cdn_origin(), Some(origin));
        selected.store = selected
            .store
            .with_native_cdn_origin(Some(origin.to_owned()));
        let selected = options
            .resolve(selected, CdnConsumer::Sdk, "fetch", &cancel)
            .await
            .unwrap();
        assert_eq!(
            selected.store.cdn_attempt(&path).is_some(),
            crab_storage::cdn::qualification_enabled(),
            "{origin}"
        );
        assert!(selected.store.cdn_attempt(&global).is_none(), "{origin}");
        let other = client
            .0
            .resolve_read_repository(&sibling, &cancel)
            .await
            .unwrap();
        assert!(other.store.cdn_attempt(&sibling_path).is_none(), "{origin}");
        let strict_origin = client.0.resolve_repository(&repo, &cancel).await.unwrap();
        assert!(strict_origin.store.cdn_attempt(&path).is_none(), "{origin}");
    }
}

#[test]
fn native_cdn_binding_rejects_custom_endpoints_and_azure_account_mismatch() {
    let options = DirectCdnOptions::public_export(
        "s3://models",
        "org/repo",
        "s3://approved-export",
        "https://downloads.example.com",
        None,
    )
    .unwrap();
    let custom = DirectStoreOptions::s3(
        S3Options::new("models", "us-east-1", "test-id", "test-key")
            .unwrap()
            .with_endpoint("https://storage.example.com"),
    );
    assert!(
        Client::builder()
            .direct_store(custom)
            .direct_cdn(options)
            .build()
            .is_err()
    );

    let options = DirectCdnOptions::public_export(
        "https://other.blob.core.windows.net/models",
        "org/repo",
        "https://sdkexport.blob.core.windows.net/approved-export",
        "https://downloads.example.com",
        None,
    )
    .unwrap();
    let azure = DirectStoreOptions::azure(
        AzureOptions::bearer("sdkfixture", "models", "test-token").unwrap(),
    );
    let Err(error) = Client::builder()
        .direct_store(azure)
        .direct_cdn(options)
        .build()
    else {
        panic!("the SDK accepted a different Azure storage account");
    };
    assert_eq!(
        error.to_string(),
        "CDN binding does not match the selected native origin"
    );
}

#[tokio::test]
async fn cancelled_private_read_leaves_the_issuer_cache_untouched() {
    let directory = tempfile::tempdir().unwrap();
    let token_cache = directory.path().join("tokens");
    let issuer = CdnIssuerOptions::new(
        "https://auth.example.com/v1/credentials",
        "https://identity.example.com",
        "crab-fixture",
        &token_cache,
    )
    .unwrap();
    let options = DirectCdnOptions::private_export(
        "gs://models",
        "org/repo",
        "https://downloads.example.com",
        issuer,
        None,
    )
    .unwrap();
    let client = Client::builder()
        .direct_store(DirectStoreOptions::gcs(
            GcsOptions::new("models", "test-token").unwrap(),
        ))
        .direct_cdn(options)
        .build()
        .unwrap();
    let cancel = CancellationToken::new();
    cancel.cancel();
    let repo = RepositoryLocator::new("org/repo").unwrap();
    let result = client.0.resolve_read_repository(&repo, &cancel).await;
    assert!(matches!(result, Err(error) if error.kind() == ErrorKind::Cancelled));
    assert!(!token_cache.exists());
}

#[tokio::test]
async fn private_read_without_viewer_grant_keeps_the_issuer_projection() {
    let directory = tempfile::tempdir().unwrap();
    let issuer = CdnIssuerOptions::new(
        "https://auth.example.com/v1/credentials",
        "https://identity.example.com",
        "crab-fixture",
        directory.path(),
    )
    .unwrap();
    let options = DirectCdnOptions::private_export(
        "gs://models",
        "org/repo",
        "https://downloads.example.com",
        issuer,
        None,
    )
    .unwrap();
    let client = Client::builder()
        .direct_store(DirectStoreOptions::gcs(
            GcsOptions::new("models", "fixture-ambient-token").unwrap(),
        ))
        .build()
        .unwrap();
    let repo = RepositoryLocator::new("org/repo").unwrap();
    let initial = client
        .0
        .resolve_repository(&repo, &CancellationToken::new())
        .await
        .unwrap();
    let initial_namespace = initial.namespace.clone();
    let scope_hash = "d".repeat(64);
    let physical_prefix = format!("org/repo/acl-views/v1/{scope_hash}/1-fixture");
    let scope = crab_storage::StorageScope {
        repo_prefix: physical_prefix.clone(),
        global_prefix: format!("{physical_prefix}/.crab"),
        source_repo: "org/repo".to_owned(),
        scope_hash,
    };
    let provider =
        crab_auth::static_credentials::StaticProvider::new(crab_auth::StaticAuthConfig {
            storage_provider: crab_storage::StorageProviderKind::Gcs,
        });
    let resolution = CredentialResolution {
        credentials: crab_auth::CloudCredentials::Gcp {
            access_token: "fixture-projected-token".into(),
            expires_at: std::time::SystemTime::now() + Duration::from_secs(120),
        },
        storage_scope: Some(scope.clone()),
        cdn: None,
    };
    let selected = options
        .bind_issuer_store(
            initial,
            Arc::new(provider),
            resolution,
            Duration::from_secs(30),
            CdnConsumer::Sdk,
            "fetch",
        )
        .unwrap();

    assert_eq!(selected.prefix, physical_prefix);
    assert_eq!(selected.store.storage_scope(), Some(&scope));
    assert_ne!(selected.namespace, initial_namespace);

    #[cfg(feature = "local")]
    {
        let mut selected = selected;
        assert!(
            options
                .checkout_binding(&selected, directory.path(), CdnConsumer::Sdk)
                .is_err()
        );
        selected.checkout_principal = Some([9; 32]);
        let binding = options
            .checkout_binding(&selected, directory.path(), CdnConsumer::Desktop)
            .unwrap();
        assert_eq!(binding.scope.as_ref(), Some(&scope));
        assert_eq!(binding.source_repo, "org/repo");
        assert_eq!(binding.issuer.as_ref().unwrap().principal, [9; 32]);
        assert_eq!(
            Some(&binding.target_identity),
            selected.store.target_identity()
        );
        let body = serde_json::to_string(&binding).unwrap();
        assert!(body.contains("\"consumer\":\"desktop\""));
        assert!(!body.contains("fixture-ambient-token"));
        assert!(!body.contains("fixture-projected-token"));
    }
}
