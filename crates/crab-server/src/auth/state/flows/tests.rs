use super::*;
use crate::{
    auth::connections::{
        ClientConfig, Draft, EffectiveEndpoints, ProtocolCapabilities, provider::ProviderSnapshot,
    },
    cells::directory::connections::{Owner, platform::lifecycle::TestCandidate},
};
use serde_json::json;
use uuid::Uuid;

fn provider() -> ProviderSnapshot {
    let connection = Uuid::from_u128(100);
    ProviderSnapshot {
        connection,
        owner: Owner::Platform,
        client: ClientConfig::Oidc {
            issuer: "https://idp.example/".into(),
            client_id: "crab".into(),
            client_secret_file: None,
        },
        callback: format!("https://git.example/auth/connections/{connection}/callback"),
        secret_version: None,
        endpoints: EffectiveEndpoints::Oidc {
            authorization_url: "https://idp.example/authorize".into(),
            token_url: "https://idp.example/token".into(),
            jwks_url: "https://idp.example/keys".into(),
        },
        capabilities: ProtocolCapabilities::Oidc {
            token_auth: crate::auth::connections::OidcTokenAuth::None,
            groups_scope: true,
            can_sign_up: false,
            authorization_response_iss_parameter_supported: false,
        },
        metadata_witness: [9; 32],
    }
}
fn sign_in(target: &str) -> Flow {
    let provider = provider();
    Flow {
        purpose: FlowPurpose::SignIn(SignInContext {
            connection: ConnectionContext {
                connection: provider.connection,
                owner: provider.owner,
                generation: 1,
                draft_version: 1,
                provider: crate::AuthProvider::Oidc,
                callback: provider.callback.clone(),
                snapshot_digest: [1; 32],
            },
            source: IdentitySource::PreparedOriginal {
                connection: provider.connection,
                preparation_digest: [2; 32],
            },
            return_to: target.into(),
        }),
        provider,
        nonce: Nonce::new("nonce".into()),
        verifier: PkceCodeVerifier::new("v".repeat(43)),
        expires_at: now_epoch().unwrap() + 60,
    }
}

#[test]
fn unsafe_return_targets_are_rejected_before_native_flow_publication() {
    for target in ["/", "/team/private?tab=issues"] {
        assert!(validate(&sign_in(target)).is_ok(), "{target}");
    }
    for target in [
        "https://other.example/",
        "//other.example/",
        "/safe\\other",
        "/safe\n",
        "/auth/callback",
        "/auth/connections/100/callback",
    ] {
        assert!(
            matches!(validate(&sign_in(target)), Err(AuthError::Invalid)),
            "{target:?}"
        );
    }
}

#[test]
fn a_client_test_intent_cannot_deserialize_as_sign_in_or_an_unbound_flow() {
    let provider = provider();
    let purpose = FlowPurpose::TestConnection(TestFlowContext {
        candidate: TestCandidate {
            draft: Draft {
                id: provider.connection,
                name: "Candidate".into(),
                client: provider.client.clone(),
                version: 1,
            },
            lifecycle_version: 0,
        },
        test: Uuid::from_u128(200),
        operator: Uuid::from_u128(300),
        reason: "Verify the actual provider callback".into(),
    });
    let mut raw = serde_json::to_value(&purpose).unwrap();
    raw["purpose"] = json!("sign_in");
    assert!(serde_json::from_value::<FlowPurpose>(raw).is_err());
    let record = StoredFlow {
        format: FLOW_FORMAT,
        state: OAuthState::new(),
        provider,
        purpose,
        nonce: "nonce".into(),
        verifier: "v".repeat(43),
        expires_at: now_epoch().unwrap() + 60,
        phase: FlowPhase::AwaitingBrowser,
    };
    let mut raw = serde_json::to_value(&record).unwrap();
    raw.as_object_mut().unwrap().remove("purpose");
    assert!(serde_json::from_value::<StoredFlow>(raw).is_err());
}
