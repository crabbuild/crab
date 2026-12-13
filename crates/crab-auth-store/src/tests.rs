use std::time::SystemTime;

use crab_auth::AzureReadScope;
#[cfg(feature = "refreshing-store")]
use crab_auth::{
    GatewayAccess, SecretString, StagingScope, TransferGrant, TransferOperation,
    TransferPermission, TransferScope, TransferTransport,
};
use crab_types::storage::StorageProviderKind;

use super::*;

#[test]
fn build_store_from_credentials_sets_provider_identity() {
    let store = build_store_from_credentials(
        "bucket",
        CloudCredentials::Aws {
            access_key_id: "access".into(),
            secret_access_key: "secret".into(),
            session_token: Some("session".into()),
            expires_at: SystemTime::UNIX_EPOCH,
            region: "us-east-1".into(),
        },
    )
    .expect("static S3 builder does not perform network I/O");

    assert_eq!(
        store.bucket_identity(),
        crab_storage::BucketIdentity::new(StorageProviderKind::S3, "bucket", "bucket")
    );
}

#[test]
fn build_store_from_credentials_propagates_checksum_qualification() {
    let store = build_store_from_credentials(
        "bucket",
        CloudCredentials::Aws {
            access_key_id: "access".into(),
            secret_access_key: "secret".into(),
            session_token: None,
            expires_at: SystemTime::UNIX_EPOCH,
            region: "us-east-1".into(),
        },
    )
    .expect("static S3 builder does not perform network I/O");

    assert_eq!(
        store.immutable_write_verification(),
        crab_storage::ImmutableWriteVerification::Sha256Checksum
    );
}

#[test]
fn build_store_from_credentials_rejects_scoped_azure_credentials() {
    let result = build_store_from_credentials(
        "bucket",
        CloudCredentials::AzureScoped {
            account: "account".into(),
            read_scopes: Vec::new(),
            write_token: AzureToken::Bearer("token".into()),
            write_prefix: "repo/staging".into(),
            expires_at: SystemTime::UNIX_EPOCH,
        },
    );

    assert!(matches!(
        result,
        Err(AuthStoreError::InvalidCredentials { .. })
    ));
}

#[test]
fn protected_push_store_rejects_scoped_azure_write_prefix_mismatch() {
    let result = build_protected_push_store(
        "container",
        CloudCredentials::AzureScoped {
            account: "account".into(),
            read_scopes: vec![AzureReadScope {
                prefix: "repo/manifest".into(),
                token: AzureToken::Bearer("read".into()),
            }],
            write_token: AzureToken::Bearer("write".into()),
            write_prefix: "repo/staging".into(),
            expires_at: SystemTime::UNIX_EPOCH,
        },
        "other/staging",
    );

    assert!(matches!(result, Err(AuthStoreError::AuthFailed { .. })));
}

#[test]
fn protected_push_store_accepts_scoped_azure_credentials() {
    let store = build_protected_push_store(
        "container",
        CloudCredentials::AzureScoped {
            account: "account".into(),
            read_scopes: vec![AzureReadScope {
                prefix: "repo/manifest".into(),
                token: AzureToken::Bearer("read".into()),
            }],
            write_token: AzureToken::Bearer("write".into()),
            write_prefix: "repo/staging".into(),
            expires_at: SystemTime::UNIX_EPOCH,
        },
        "repo/staging",
    )
    .expect("Azure builder construction does not perform network I/O");

    assert_eq!(store.staging_write_prefix(), Some("repo/staging"));
    assert_eq!(
        store.native_cdn_origin(),
        Some("https://account.blob.core.windows.net/container")
    );
    assert_eq!(
        store.bucket_identity(),
        crab_storage::BucketIdentity::new(StorageProviderKind::Azure, "container", "container")
    );
}

#[cfg(feature = "refreshing-store")]
#[test]
fn managed_grant_routes_global_objects_inside_its_repository_scope() {
    let repository_id = uuid::Uuid::now_v7();
    let repository_prefix = format!("environments/test/repositories/{repository_id}");
    let grant = TransferGrant {
        schema_version: 1,
        grant_id: uuid::Uuid::now_v7(),
        repository_id,
        operation: TransferOperation::Fetch,
        expires_at: time::OffsetDateTime::now_utc() + time::Duration::minutes(5),
        permissions: vec![TransferPermission::ReadObject],
        storage_scope: TransferScope {
            repository_prefix: repository_prefix.clone(),
            staging: None,
        },
        transport: TransferTransport::Gateway {
            gateway: GatewayAccess {
                service_url: "https://objects.crab.test/v1".to_owned(),
                token: SecretString::new("grant-token").expect("valid test token"),
            },
        },
        cdn: None,
        cdn_approval_sha256: None,
    };

    let managed = build_store_from_transfer_grant(&grant, reqwest::Client::new())
        .expect("build managed store");
    let layout = crab_storage::StoreLayout::new(managed.store, managed.repository_prefix.clone());

    assert_eq!(layout.repo_prefix(), repository_prefix);
    assert_eq!(layout.global_prefix(), format!("{repository_prefix}/.crab"));
}

#[cfg(feature = "refreshing-store")]
#[test]
fn managed_push_store_preserves_canonical_reads_and_routes_exact_staging_writes() {
    let repository_id = uuid::Uuid::now_v7();
    let push_id = uuid::Uuid::now_v7();
    let repository_prefix = format!("environments/test/repositories/{repository_id}");
    let staging_prefix = format!("{repository_prefix}/staging/{}", push_id.simple());
    let read = ManagedStore {
        store: Store::new(std::sync::Arc::new(object_store::memory::InMemory::new())),
        repository_prefix: repository_prefix.clone(),
    };
    let grant = TransferGrant {
        schema_version: 1,
        grant_id: uuid::Uuid::now_v7(),
        repository_id,
        operation: TransferOperation::PushUpload,
        expires_at: time::OffsetDateTime::now_utc() + time::Duration::minutes(5),
        permissions: vec![TransferPermission::CreateImmutableObject],
        storage_scope: TransferScope {
            repository_prefix: repository_prefix.clone(),
            staging: Some(StagingScope {
                push_id,
                prefix: staging_prefix.clone(),
            }),
        },
        transport: TransferTransport::Gateway {
            gateway: GatewayAccess {
                service_url: "https://objects.crab.test/v1".to_owned(),
                token: SecretString::new("push-token").expect("valid test token"),
            },
        },
        cdn: None,
        cdn_approval_sha256: None,
    };

    let managed = build_push_store_from_transfer_grant(read, &grant, reqwest::Client::new())
        .expect("compose managed push store");

    assert_eq!(managed.repository_prefix, repository_prefix);
    assert_eq!(
        managed.store.staging_write_prefix(),
        Some(staging_prefix.as_str())
    );
}
