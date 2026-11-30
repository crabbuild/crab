use super::*;
use crate::auth::{
    StoredSession,
    connections::{EffectiveEndpoints, ProtocolCapabilities, TestEvidence},
};
use crate::cells::directory::{IdentityKey, identities::Identity as QualifiedIdentity};

fn snapshot() -> RuntimeSnapshot {
    let connection = Uuid::from_u128(100);
    RuntimeSnapshot {
        connection,
        owner: Owner::Platform,
        generation: 1,
        draft_version: 1,
        test: Uuid::from_u128(200),
        evidence: TestEvidence {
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
            network_evidence: [9; 32],
        },
    }
}
fn progress(snapshot: &RuntimeSnapshot) -> Progress {
    Progress {
        connection: snapshot.connection,
        connection_version: 1,
        client: snapshot.evidence.client.clone(),
        actor: Uuid::from_u128(1),
        reason: "Qualify the original client".into(),
        after: None,
        copied: 1,
        complete: true,
    }
}
fn binding(snapshot: &RuntimeSnapshot) -> Binding {
    Binding {
        id: Uuid::from_u128(300),
        account: Uuid::from_u128(400),
        owner: snapshot.owner,
        identity: QualifiedIdentity {
            connection: snapshot.connection,
            identity: IdentityKey {
                issuer: snapshot.evidence.client.issuer().into(),
                subject: "subject".into(),
            },
        },
        active: true,
        version: 2,
        incarnation: 1,
    }
}
fn evidence() -> AuthenticationEvidence {
    AuthenticationEvidence {
        verified_at: now_epoch().unwrap(),
        auth_time: None,
        acr: None,
        amr: vec![],
    }
}
fn context() -> (SessionContext, Binding) {
    let snapshot = snapshot();
    let source = IdentitySource::for_connection(&snapshot, &progress(&snapshot)).unwrap();
    let binding = binding(&snapshot);
    (
        SessionContext::new(&snapshot, source, &binding, evidence()).unwrap(),
        binding,
    )
}

#[test]
fn session_binding_cannot_be_replaced_by_account_owner_revision_or_claim_alias() {
    let (context, original) = context();
    context
        .identity
        .validate_binding(original.account, &original.identity.identity, &original)
        .unwrap();
    for change in [
        "account",
        "binding",
        "owner",
        "version",
        "incarnation",
        "inactive",
        "claims",
        "connection",
    ] {
        let mut current = original.clone();
        match change {
            "account" => current.account = Uuid::from_u128(401),
            "binding" => current.id = Uuid::from_u128(301),
            "owner" => {
                current.owner = Owner::Tenant {
                    tenant: Uuid::from_u128(500),
                }
            }
            "version" => current.version += 1,
            "incarnation" => current.incarnation += 1,
            "inactive" => current.active = false,
            "claims" => current.identity.identity.subject = "another-subject".into(),
            "connection" => current.identity.connection = Uuid::from_u128(101),
            _ => unreachable!(),
        }
        assert!(
            context
                .identity
                .validate_binding(original.account, &original.identity.identity, &current)
                .is_err(),
            "{change}"
        );
    }
}

#[test]
fn a_captured_connection_context_pins_the_full_active_registration() {
    let original = snapshot();
    let captured = ConnectionContext::new(&original).unwrap();
    assert!(captured.matches(&original).unwrap());
    for change in [
        "generation",
        "draft",
        "test",
        "callback",
        "client",
        "endpoint",
        "capabilities",
        "evidence",
    ] {
        let mut current = original.clone();
        match change {
            "generation" => current.generation += 1,
            "draft" => current.draft_version += 1,
            "test" => current.test = Uuid::from_u128(201),
            "callback" => {
                current.evidence.callback = current
                    .evidence
                    .callback
                    .replace("git.example", "other.example")
            }
            "client" => match &mut current.evidence.client {
                ClientConfig::Oidc { client_id, .. } => *client_id = "other-client".into(),
                _ => unreachable!(),
            },
            "endpoint" => match &mut current.evidence.endpoints {
                EffectiveEndpoints::Oidc { token_url, .. } => {
                    *token_url = "https://idp.example/replaced-token".into()
                }
                _ => unreachable!(),
            },
            "capabilities" => {
                current.evidence.capabilities = ProtocolCapabilities::Oidc {
                    token_auth: crate::auth::connections::OidcTokenAuth::None,
                    groups_scope: false,
                    can_sign_up: false,
                    authorization_response_iss_parameter_supported: false,
                }
            }
            "evidence" => current.evidence.network_evidence = [8; 32],
            _ => unreachable!(),
        }
        assert!(!captured.matches(&current).unwrap(), "{change}");
    }
}

#[test]
fn original_lifecycle_facts_do_not_follow_equal_claims_to_another_connection() {
    let original = snapshot();
    let prepared = progress(&original);
    let source = IdentitySource::for_connection(&original, &prepared).unwrap();
    let mut other = original.clone();
    other.connection = Uuid::from_u128(101);
    other.evidence.callback = format!(
        "https://git.example/auth/connections/{}/callback",
        other.connection
    );
    other.validate().unwrap();
    assert!(!source.matches(&prepared, &other).unwrap());
    let mut renamed = original.clone();
    renamed.generation += 1;
    renamed.draft_version += 1;
    assert!(source.matches(&prepared, &renamed).unwrap());
    assert!(SignInContext::new(&renamed, &prepared, "/".into()).is_ok());
    assert!(
        !ConnectionContext::new(&original)
            .unwrap()
            .matches(&renamed)
            .unwrap()
    );
    let mut incomplete = prepared;
    incomplete.complete = false;
    assert!(IdentitySource::for_connection(&original, &incomplete).is_err());
}

#[test]
fn authentication_evidence_preserves_optional_facts_without_inventing_assurance() {
    let now = now_epoch().unwrap();
    let absent = AuthenticationEvidence {
        verified_at: now,
        auth_time: None,
        acr: None,
        amr: vec![],
    };
    absent.validate(crate::AuthProvider::Oidc, now).unwrap();
    absent.validate(crate::AuthProvider::GitHub, now).unwrap();
    let supplied = AuthenticationEvidence {
        verified_at: now,
        auth_time: Some(now),
        acr: Some("urn:example:assurance".into()),
        amr: vec!["pwd".into(), "mfa".into()],
    };
    supplied.validate(crate::AuthProvider::Oidc, now).unwrap();
    assert_eq!(
        serde_json::from_value::<AuthenticationEvidence>(serde_json::to_value(&supplied).unwrap())
            .unwrap(),
        supplied
    );
    assert!(supplied.validate(crate::AuthProvider::GitHub, now).is_err());
    let mut future = supplied.clone();
    future.auth_time = Some(now + 61);
    assert!(future.validate(crate::AuthProvider::Oidc, now).is_err());
    let mut oversized = supplied;
    oversized.amr = vec!["pwd".into(); 17];
    assert!(oversized.validate(crate::AuthProvider::Oidc, now).is_err());
}

#[test]
fn stored_sessions_require_explicit_connection_source_and_binding_context() {
    let (context, binding) = context();
    let record = StoredSession {
        format: super::super::SESSION_FORMAT,
        context,
        account: binding.account,
        identity: Identity {
            issuer: binding.identity.identity.issuer,
            subject: binding.identity.identity.subject,
            name: "Recorded name".into(),
        },
        account_revision: 0,
        provisioning_revision: 0,
        groups: vec![],
        csrf: "csrf".into(),
        expires_at: now_epoch().unwrap() + 60,
        git_tokens: vec![],
    };
    let valid = serde_json::to_value(&record).unwrap();
    for field in ["context", "generation", "source", "incarnation"] {
        let mut raw = valid.clone();
        match field {
            "context" => {
                raw.as_object_mut().unwrap().remove("context");
            }
            "generation" => {
                raw["context"]["identity"]["connection"]
                    .as_object_mut()
                    .unwrap()
                    .remove("generation");
            }
            "source" => {
                raw["context"]["identity"]
                    .as_object_mut()
                    .unwrap()
                    .remove("source");
            }
            "incarnation" => {
                raw["context"]["identity"]["binding"]
                    .as_object_mut()
                    .unwrap()
                    .remove("incarnation");
            }
            _ => unreachable!(),
        }
        assert!(
            serde_json::from_value::<StoredSession>(raw).is_err(),
            "{field}"
        );
    }
}

#[test]
fn independent_context_requires_a_different_connection_and_the_exact_completed_original_proof() {
    let initial = snapshot();
    let prepared = progress(&initial);
    let mut other = initial.clone();
    other.connection = Uuid::from_u128(101);
    other.evidence.callback = format!(
        "https://git.example/auth/connections/{}/callback",
        other.connection
    );
    let source = IdentitySource::for_connection(&other, &prepared).unwrap();
    assert!(
        matches!(&source,IdentitySource::Independent{original_connection,..} if *original_connection==initial.connection)
    );
    assert!(source.matches(&prepared, &other).unwrap());
    assert!(!source.matches(&prepared, &initial).unwrap());
    let mut changed = prepared.clone();
    changed.connection_version += 1;
    assert!(!source.matches(&changed, &other).unwrap());
    changed.complete = false;
    assert!(matches!(
        source.matches(&changed, &other),
        Err(AuthError::PreparationRequired)
    ));
}
