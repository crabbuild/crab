use super::*;
use crate::{
    cells::{
        Address,
        directory::{
            GetDirectoryRevision, IdentityKey,
            identities::{Binding, Identity},
        },
        tenant::{
            Account,
            sso::{AssurancePolicy, AssuranceRequirement, ParentSession, SsoCandidate},
        },
    },
    tests::http::Harness,
};
use serde_json::json;

async fn exchange_url(h: &Harness, destination: Url) -> (String, Nonce) {
    let nonce = destination
        .query_pairs()
        .find(|(key, _)| key == "nonce")
        .unwrap()
        .1
        .into_owned();
    let response = h.http.get(destination).send().await.unwrap();
    assert!(response.status().is_redirection());
    let callback = Url::parse(response.headers()["location"].to_str().unwrap()).unwrap();
    let code = callback
        .query_pairs()
        .find(|(key, _)| key == "code")
        .unwrap()
        .1
        .into_owned();
    (code, Nonce::new(nonce))
}

// The provider test supplies explicit native authority as its dependency. Its
// runtime evidence is earned by a real OAuth exchange, not fabricated test facts.
async fn candidate(h: &Harness, key: &[u8; 32]) -> SsoCandidate {
    let cookie = h.login().await;
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(axum::http::header::COOKIE, cookie.parse().unwrap());
    let auth = h.server.auth.as_ref().unwrap();
    let principal = auth.principal(&headers).await.unwrap();
    let session = principal.user_session().unwrap();
    let pins = auth.state.session_issuance(session).await.unwrap().unwrap();
    let tenant = Uuid::now_v7();
    let connection = Uuid::now_v7();
    let selected = resolve_connection_test(
        connection,
        Owner::Tenant { tenant },
        &oidc(&h.provider, None),
        &h.origin.parse().unwrap(),
        key,
    )
    .await
    .unwrap();
    let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
    let nonce = Nonce::new_random();
    let url = selected
        .begin(&CsrfToken::new_random(), &nonce, &challenge)
        .unwrap();
    let (code, _) = exchange_url(h, url).await;
    let evidence = selected.finish(&code, &nonce, verifier).await.unwrap();
    let now = crate::auth::now_epoch().unwrap();
    SsoCandidate {
        tenant,
        request: Uuid::now_v7(),
        authorization: Uuid::now_v7(),
        member: Account {
            actor: session.account,
            active: true,
            administrator: false,
            version: 1,
            incarnation: 1,
        },
        availability_revision: 1,
        policy_revision: 1,
        policy_digest: [4; 32],
        policy: AssurancePolicy {
            max_auth_age_secs: 120,
            requirement: AssuranceRequirement::ExactAcr {
                value: "urn:example:qualified".into(),
            },
        },
        runtime: RuntimeSnapshot {
            connection,
            owner: Owner::Tenant { tenant },
            generation: 1,
            draft_version: 1,
            test: Uuid::now_v7(),
            evidence,
        },
        parent: ParentSession {
            account: session.account,
            key: session.session_key,
            digest: [5; 32],
            identity: session.context.identity.clone(),
            expires_at: session.expires_at,
            account_revision: pins.0,
            provisioning_revision: pins.1,
        },
        binding: Binding {
            id: Uuid::now_v7(),
            account: session.account,
            owner: Owner::Tenant { tenant },
            identity: Identity {
                connection,
                identity: IdentityKey {
                    issuer: h.provider.issuer.clone(),
                    subject: "alice-id".into(),
                },
            },
            active: true,
            version: 1,
            incarnation: 1,
        },
        source_revision: 1,
        authorization_revision: 0,
        requested_at: now,
    }
}

async fn authorize(
    h: &Harness,
    selected: &tenant_sso::ResolvedTenantSso,
) -> (String, Nonce, PkceCodeVerifier) {
    let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
    let nonce = Nonce::new_random();
    let destination = selected
        .begin(&CsrfToken::new_random(), &nonce, &challenge)
        .unwrap();
    let params = destination
        .query_pairs()
        .collect::<std::collections::BTreeMap<_, _>>();
    assert_eq!(params["scope"], "openid");
    assert_eq!(params["max_age"], "120");
    assert_eq!(params["acr_values"], "urn:example:qualified");
    assert!(!params.contains_key("claims"));
    assert!(!params.contains_key("prompt"));
    let (code, returned_nonce) = exchange_url(h, destination).await;
    assert_eq!(returned_nonce.secret(), nonce.secret());
    (code, nonce, verifier)
}

#[tokio::test(flavor = "multi_thread")]
async fn tenant_sso_earns_only_exact_age_acr_sid_and_recoverable_candidate_bound_proof_without_enrollment()
 {
    let h = Harness::new(false).await;
    let key = [71; 32];
    let candidate = candidate(&h, &key).await;
    let before = h
        .server
        .cells()
        .unwrap()
        .query::<GetDirectoryRevision>(Address::Directory, None, ())
        .await
        .unwrap()
        .output;
    let now = crate::auth::now_epoch().unwrap();
    h.provider.claims.lock().await.extend(serde_json::from_value::<serde_json::Map<String,serde_json::Value>>(json!({"auth_time":now-10,"acr":"urn:example:qualified","sid":"idp-session-only","groups":["not-a-tenant-grant"]})).unwrap());
    let selected = resolve_tenant_sso(&candidate, &h.origin.parse().unwrap(), &key)
        .await
        .unwrap();
    assert!(selected.snapshot().validate().is_err());
    let (code, nonce, verifier) = authorize(&h, &selected).await;
    let accepted = selected.finish(&code, &nonce, verifier).await.unwrap();
    assert_eq!(accepted.evidence().auth_time, now - 10);
    assert_eq!(
        accepted.evidence().sid,
        Some(
            tenant_sid(
                candidate.tenant,
                candidate.runtime.connection,
                &candidate.runtime.evidence.client,
                "idp-session-only",
                &key
            )
            .unwrap()
        )
    );
    assert_ne!(
        accepted.evidence().sid,
        Some(
            tenant_sid(
                Uuid::now_v7(),
                candidate.runtime.connection,
                &candidate.runtime.evidence.client,
                "idp-session-only",
                &key
            )
            .unwrap()
        )
    );
    let encoded = serde_json::to_string(accepted.evidence()).unwrap();
    for raw in [
        "idp-session-only",
        "alice-id",
        "not-a-tenant-grant",
        "groups",
    ] {
        assert!(!encoded.contains(raw), "{raw}");
    }
    let metadata = h.provider.metadata_requests.load(Ordering::SeqCst);
    let mut wrong_snapshot = selected.snapshot().clone();
    wrong_snapshot.callback = format!("{}/auth/connections/{}/callback", h.origin, Uuid::now_v7());
    assert!(
        resume_tenant_sso(
            &wrong_snapshot,
            &candidate,
            &h.origin.parse().unwrap(),
            &key
        )
        .await
        .is_err()
    );
    assert_eq!(
        h.provider.metadata_requests.load(Ordering::SeqCst),
        metadata
    );
    let exchanges = h.provider.exchanges.load(Ordering::SeqCst);
    validate_accepted_proof(
        &candidate,
        selected.snapshot(),
        accepted.evidence(),
        &accepted.commitment(),
        &key,
    )
    .unwrap();
    let mut altered = accepted.evidence().clone();
    altered.auth_time += 1;
    assert!(
        validate_accepted_proof(
            &candidate,
            selected.snapshot(),
            &altered,
            &accepted.commitment(),
            &key
        )
        .is_err()
    );
    let mut altered = candidate.clone();
    altered.authorization = Uuid::now_v7();
    assert!(
        validate_accepted_proof(
            &altered,
            selected.snapshot(),
            accepted.evidence(),
            &accepted.commitment(),
            &key
        )
        .is_err()
    );
    assert!(
        validate_accepted_proof(
            &candidate,
            selected.snapshot(),
            accepted.evidence(),
            &accepted.commitment(),
            &[72; 32]
        )
        .is_err()
    );
    assert_eq!(h.provider.exchanges.load(Ordering::SeqCst), exchanges);
    assert_eq!(
        h.server
            .cells()
            .unwrap()
            .query::<GetDirectoryRevision>(Address::Directory, None, ())
            .await
            .unwrap()
            .output,
        before
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn tenant_sso_refuses_missing_stale_future_or_wrong_assurance_subject_and_signed_sid() {
    let h = Harness::new(false).await;
    let key = [73; 32];
    let candidate = candidate(&h, &key).await;
    let selected = resolve_tenant_sso(&candidate, &h.origin.parse().unwrap(), &key)
        .await
        .unwrap();
    let now = crate::auth::now_epoch().unwrap();
    for overrides in [
        json!({"acr":"urn:example:qualified"}),
        json!({"auth_time":now-121,"acr":"urn:example:qualified"}),
        json!({"auth_time":now+600,"acr":"urn:example:qualified"}),
        json!({"auth_time":now}),
        json!({"auth_time":now,"acr":"urn:example:ignored-request"}),
        json!({"auth_time":now,"acr":"urn:example:qualified","sub":"other-account"}),
        json!({"auth_time":now,"acr":"urn:example:qualified","sid":23}),
        json!({"auth_time":now,"acr":"urn:example:qualified","sid":null}),
        json!({"auth_time":now,"acr":"urn:example:qualified","sid":""}),
        json!({"auth_time":now,"acr":"urn:example:qualified","sid":"line\nbreak"}),
    ] {
        *h.provider.claims.lock().await = serde_json::from_value(overrides.clone()).unwrap();
        let (code, nonce, verifier) = authorize(&h, &selected).await;
        assert!(
            selected.finish(&code, &nonce, verifier).await.is_err(),
            "{overrides}"
        );
    }
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn tenant_sso_refuses_owner_or_material_changes_before_exchange_and_logout_uses_keys_without_secret_mount()
 {
    let h = Harness::new(false).await;
    let key = [74; 32];
    let mut candidate = candidate(&h, &key).await;
    let before = h.provider.metadata_requests.load(Ordering::SeqCst);
    for owner in [
        Owner::Platform,
        Owner::Tenant {
            tenant: Uuid::now_v7(),
        },
    ] {
        let mut altered = candidate.clone();
        altered.runtime.owner = owner;
        assert!(
            resolve_tenant_sso(&altered, &h.origin.parse().unwrap(), &key)
                .await
                .is_err()
        );
    }
    assert_eq!(h.provider.metadata_requests.load(Ordering::SeqCst), before);
    let file = secret();
    h.provider.confidential.store(true, Ordering::SeqCst);
    let config = oidc(&h.provider, Some(&file));
    let tested = resolve_connection_test(
        candidate.runtime.connection,
        candidate.runtime.owner,
        &config,
        &h.origin.parse().unwrap(),
        &key,
    )
    .await
    .unwrap();
    let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
    let nonce = Nonce::new_random();
    let url = tested
        .begin(&CsrfToken::new_random(), &nonce, &challenge)
        .unwrap();
    let (code, _) = exchange_url(&h, url).await;
    candidate.runtime.evidence = tested.finish(&code, &nonce, verifier).await.unwrap();
    let selected = resolve_tenant_sso(&candidate, &h.origin.parse().unwrap(), &key)
        .await
        .unwrap();
    let (code, nonce, verifier) = authorize(&h, &selected).await;
    std::fs::remove_file(file.path()).unwrap();
    let exchanges = h.provider.exchanges.load(Ordering::SeqCst);
    assert!(selected.finish(&code, &nonce, verifier).await.is_err());
    assert_eq!(h.provider.exchanges.load(Ordering::SeqCst), exchanges);
    assert!(
        tenant_logout_verification(
            &candidate.runtime,
            candidate.tenant,
            &h.origin.parse().unwrap()
        )
        .await
        .is_ok()
    );
    assert!(
        logout_verification(&candidate.runtime, &h.origin.parse().unwrap())
            .await
            .is_err()
    );
    assert!(selected.snapshot().validate().is_err());
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn signed_authentication_policy_uses_explicit_tenant_age_without_inheriting_link_freshness_or_acr()
 {
    let h = Harness::new(false).await;
    let key = [75; 32];
    let mut candidate = candidate(&h, &key).await;
    candidate.policy.max_auth_age_secs = 28_800;
    candidate.policy.requirement = AssuranceRequirement::SignedAuthentication;
    let selected = resolve_tenant_sso(&candidate, &h.origin.parse().unwrap(), &key)
        .await
        .unwrap();
    let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
    let nonce = Nonce::new_random();
    let destination = selected
        .begin(&CsrfToken::new_random(), &nonce, &challenge)
        .unwrap();
    let pairs = destination
        .query_pairs()
        .collect::<std::collections::BTreeMap<_, _>>();
    assert_eq!(pairs["max_age"], "28800");
    assert!(!pairs.contains_key("acr_values"));
    assert!(!pairs.contains_key("claims"));
    let auth_time = crate::auth::now_epoch().unwrap() - 3600;
    h.provider
        .claims
        .lock()
        .await
        .insert("auth_time".into(), json!(auth_time));
    let (code, _) = exchange_url(&h, destination).await;
    let accepted = selected.finish(&code, &nonce, verifier).await.unwrap();
    assert_eq!(accepted.evidence().auth_time, auth_time);
    assert_eq!(accepted.evidence().acr, None);
    assert_eq!(accepted.evidence().sid, None);
    let before = h.provider.metadata_requests.load(Ordering::SeqCst);
    for age in [0, 28_801, u64::MAX] {
        candidate.policy.max_auth_age_secs = age;
        assert!(
            resolve_tenant_sso(&candidate, &h.origin.parse().unwrap(), &key)
                .await
                .is_err()
        );
    }
    assert_eq!(h.provider.metadata_requests.load(Ordering::SeqCst), before);
    h.close().await;
}

#[test]
fn tenant_sid_tombstones_are_oidc_application_bound_and_survive_secret_reference_rotation() {
    let tenant = Uuid::now_v7();
    let connection = Uuid::now_v7();
    let key = [76; 32];
    let client = ClientConfig::Oidc {
        issuer: "https://first.identity.example".into(),
        client_id: "first-application".into(),
        client_secret_file: Some("/mounted/old-secret".into()),
    };
    let ended = tenant_sid(tenant, connection, &client, "same-idp-sid", &key).unwrap();
    let mut other_issuer = client.clone();
    let ClientConfig::Oidc { issuer, .. } = &mut other_issuer else {
        panic!("OIDC test client")
    };
    *issuer = "https://second.identity.example".into();
    assert_ne!(
        tenant_sid(tenant, connection, &other_issuer, "same-idp-sid", &key).unwrap(),
        ended
    );
    let mut other_app = client.clone();
    let ClientConfig::Oidc { client_id, .. } = &mut other_app else {
        panic!("OIDC test client")
    };
    *client_id = "second-application".into();
    assert_ne!(
        tenant_sid(tenant, connection, &other_app, "same-idp-sid", &key).unwrap(),
        ended
    );
    let mut rotated = client.clone();
    let ClientConfig::Oidc {
        client_secret_file, ..
    } = &mut rotated
    else {
        panic!("OIDC test client")
    };
    *client_secret_file = Some("/mounted/new-secret".into());
    assert_eq!(
        tenant_sid(tenant, connection, &rotated, "same-idp-sid", &key).unwrap(),
        ended
    );
}
