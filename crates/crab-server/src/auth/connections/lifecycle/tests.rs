use super::ProtocolCapabilities;

#[test]
fn authorization_response_issuer_uses_the_tested_metadata_and_exact_decoded_string() {
    let expected = "https://identity.example";
    for advertised in [false, true] {
        let capabilities = ProtocolCapabilities::Oidc {
            token_auth: crate::auth::connections::OidcTokenAuth::None,
            groups_scope: false,
            can_sign_up: false,
            authorization_response_iss_parameter_supported: advertised,
        };
        assert_eq!(
            capabilities
                .validate_authorization_response(expected, None)
                .is_ok(),
            !advertised
        );
        // Matching unadvertised issuers are the installation's explicit policy;
        // advertised support always requires the parameter, including errors.
        assert!(
            capabilities
                .validate_authorization_response(expected, Some(expected))
                .is_ok()
        );
        for issuer in [
            "",
            "https://different.example",
            "https://identity.example/",
            "https%3A%2F%2Fidentity.example",
        ] {
            assert!(
                capabilities
                    .validate_authorization_response(expected, Some(issuer))
                    .is_err()
            );
        }
    }
}

#[test]
fn github_has_no_oidc_flags_but_a_supplied_issuer_must_still_match() {
    let capabilities = ProtocolCapabilities::GitHub;
    assert!(!capabilities.groups_scope());
    assert!(!capabilities.can_sign_up());
    assert!(!capabilities.authorization_response_iss_parameter_supported());
    assert!(
        capabilities
            .validate_authorization_response("https://github.com", None)
            .is_ok()
    );
    assert!(
        capabilities
            .validate_authorization_response(
                "https://github.com",
                Some("https://different.example")
            )
            .is_err()
    );
}

#[test]
fn tested_token_authentication_must_match_the_actual_client_secret_registration() {
    use crate::auth::connections::{
        ClientConfig, EffectiveEndpoints, OidcTokenAuth, TestEvidence, provider::ProviderSnapshot,
    };
    use crate::cells::directory::connections::Owner;
    let connection = uuid::Uuid::from_u128(1);
    for secret in [false, true] {
        for token_auth in [
            OidcTokenAuth::None,
            OidcTokenAuth::Basic,
            OidcTokenAuth::Post,
        ] {
            let evidence = TestEvidence {
                client: ClientConfig::Oidc {
                    issuer: "https://identity.example".into(),
                    client_id: "crab".into(),
                    client_secret_file: secret.then(|| "/run/secrets/oidc-client".into()),
                },
                callback: format!("https://crab.example/auth/connections/{connection}/callback"),
                secret_version: secret.then_some([1; 32]),
                endpoints: EffectiveEndpoints::Oidc {
                    authorization_url: "https://identity.example/authorize".into(),
                    token_url: "https://identity.example/token".into(),
                    jwks_url: "https://identity.example/jwks".into(),
                },
                capabilities: ProtocolCapabilities::Oidc {
                    token_auth,
                    groups_scope: false,
                    can_sign_up: false,
                    authorization_response_iss_parameter_supported: false,
                },
                network_evidence: [2; 32],
            };
            let expected = secret == (token_auth != OidcTokenAuth::None);
            assert_eq!(evidence.validate(connection).is_ok(), expected);
            let snapshot = ProviderSnapshot {
                connection,
                owner: Owner::Platform,
                client: evidence.client,
                callback: evidence.callback,
                secret_version: evidence.secret_version,
                endpoints: evidence.endpoints,
                capabilities: evidence.capabilities,
                metadata_witness: [3; 32],
            };
            assert_eq!(snapshot.validate().is_ok(), expected);
        }
    }
}

#[test]
fn old_oidc_capability_documents_cannot_implicitly_choose_a_token_authentication_method() {
    let old = serde_json::json!({"protocol":"oidc","groups_scope":false,"can_sign_up":false,"authorization_response_iss_parameter_supported":false});
    assert!(serde_json::from_value::<ProtocolCapabilities>(old).is_err());
}
