use super::fixture::Fixture;
use crate::auth::{
    connections::{ClientConfig, EffectiveEndpoints, OidcTokenAuth, ProtocolCapabilities},
    tenant_credentials::storage,
};
use crate::cells::directory::connections::oidc_applications::Application;
use axum::http::StatusCode;
use reqwest::Method;
use serde_json::json;
use std::{path::PathBuf, sync::atomic::Ordering};
use uuid::Uuid;

async fn saved(f: &Fixture) -> storage::Pending {
    let (credential, _) = f.pat(&f.parent).await;
    f.sso(&f.parent, f.tenant.binding, "alice-id").await;
    let input = f.input(credential);
    let request: Uuid = serde_json::from_value(input["request_id"].clone()).unwrap();
    f.auth()
        .tenant_credential_commit_fault
        .store(1, Ordering::SeqCst);
    assert_eq!(
        f.h.write(
            Method::POST,
            &format!("{}/requests", f.root()),
            &f.parent,
            input
        )
        .await
        .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    storage::read(f.auth(), f.tenant.alice, f.tenant.tenant, request)
        .await
        .unwrap()
        .unwrap()
        .0
}

#[tokio::test(flavor = "multi_thread")]
async fn pending_records_refuse_wrong_scope_unknown_fields_and_retired_format_without_native_effects()
 {
    let f = Fixture::new().await;
    let original = saved(&f).await;
    let request = original.input.candidate.request;
    let path = storage::path(f.auth(), f.tenant.alice, f.tenant.tenant, request).unwrap();
    let (_, mut etag) = f
        .auth()
        .state
        .store
        .get_with_etag_bounded(&path, 256 * 1024)
        .await
        .unwrap();
    for (field, value) in [("format", json!(0)), ("actor", json!(f.tenant.bob))] {
        let mut malformed = serde_json::to_value(&original).unwrap();
        malformed[field] = value;
        etag = f
            .auth()
            .state
            .store
            .update(&path, serde_json::to_vec(&malformed).unwrap().into(), etag)
            .await
            .unwrap();
        assert!(
            storage::read(f.auth(), f.tenant.alice, f.tenant.tenant, request)
                .await
                .is_err()
        );
    }
    f.auth()
        .state
        .store
        .update(&path, serde_json::to_vec(&original).unwrap().into(), etag)
        .await
        .unwrap();
    for (account, tenant, request) in [
        (f.tenant.bob, f.tenant.tenant, request),
        (f.tenant.alice, Uuid::now_v7(), request),
        (f.tenant.alice, f.tenant.tenant, Uuid::now_v7()),
    ] {
        let path = storage::path(f.auth(), account, tenant, request).unwrap();
        f.auth()
            .state
            .store
            .create_strict(&path, serde_json::to_vec(&original).unwrap().into())
            .await
            .unwrap();
        assert!(
            storage::read(f.auth(), account, tenant, request)
                .await
                .is_err()
        );
    }
    assert!(
        storage::read(f.auth(), f.tenant.alice, f.tenant.tenant, request)
            .await
            .unwrap()
            .unwrap()
            .0
            == original
    );
    assert!(f.native_result(request).await.is_none());
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn shared_pending_byte_budget_roundtrips_maximal_native_shape_and_rejects_oversized_writes() {
    let f = Fixture::new().await;
    let mut record = saved(&f).await;
    let url = || {
        let prefix = "https://long.example/";
        format!("{prefix}{}", "🦀".repeat(4096 - prefix.chars().count()))
    };
    let issuer = url();
    let candidate = &mut record.input.candidate;
    candidate.request = Uuid::now_v7();
    candidate.authorization = Uuid::now_v7();
    candidate.parent.identity.connection.callback = url();
    candidate.credential.identity.connection.callback = url();
    candidate.sso.binding.identity.identity.issuer = issuer.clone();
    candidate.sso.binding.identity.identity.subject = "🦀".repeat(1024);
    candidate.runtime.evidence.client = ClientConfig::Oidc {
        issuer,
        client_id: "🦀".repeat(1024),
        client_secret_file: Some(PathBuf::from(format!("/{}", "🦀".repeat(4095)))),
    };
    candidate.runtime.evidence.secret_version = Some([7; 32]);
    candidate.runtime.evidence.capabilities = ProtocolCapabilities::Oidc {
        token_auth: OidcTokenAuth::Basic,
        groups_scope: false,
        can_sign_up: false,
        authorization_response_iss_parameter_supported: false,
    };
    candidate.runtime.evidence.endpoints = EffectiveEndpoints::Oidc {
        authorization_url: url(),
        token_url: url(),
        jwks_url: url(),
    };
    assert!(candidate.validate_shape().is_err());
    // The enlarged client changes its application identity. Preserve the strict
    // runtime/reference relation without claiming a real registration here.
    candidate.sso.application = Application::from_client(&candidate.runtime.evidence.client)
        .unwrap()
        .unwrap()
        .key()
        .unwrap();
    record.input.reason = "🦀".repeat(512);
    // Shape-only storage qualification: these modeled maximum fields are not
    // fresh Directory, mounted-secret or cryptographic driver authority.
    record.validate().unwrap();
    let bytes = serde_json::to_vec(&record).unwrap();
    assert!(bytes.len() > 128 * 1024 && bytes.len() < 256 * 1024);
    storage::create(f.auth(), &record).await.unwrap();
    let request = record.input.candidate.request;
    assert!(
        storage::read(f.auth(), f.tenant.alice, f.tenant.tenant, request)
            .await
            .unwrap()
            .unwrap()
            .0
            == record
    );
    let mut oversized = record.clone();
    oversized.input.candidate.request = Uuid::now_v7();
    oversized
        .input
        .candidate
        .parent
        .identity
        .connection
        .callback = "x".repeat(256 * 1024);
    assert!(storage::create(f.auth(), &oversized).await.is_err());
    assert!(
        storage::read(
            f.auth(),
            f.tenant.alice,
            f.tenant.tenant,
            oversized.input.candidate.request
        )
        .await
        .unwrap()
        .is_none()
    );
    assert!(f.native_result(request).await.is_none());
    f.h.close().await;
}
