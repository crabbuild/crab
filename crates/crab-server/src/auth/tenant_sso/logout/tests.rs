use super::*;
use crate::{
    cells::{
        application::Mutation,
        directory::{
            GetDirectoryRevision,
            connections::{ClaimConnection, ConnectionClaim},
        },
        tenant::{
            self,
            connections::{self, qualification, runtime as lifecycle},
        },
    },
    tests::http::{Harness, KEY_ONE, KEY_TWO},
};
use jsonwebtoken::{EncodingKey, Header};
use openidconnect::{CsrfToken, Nonce, PkceCodeChallenge};
use serde_json::json;
use std::sync::atomic::Ordering;

struct Fixture {
    h: Harness,
    tenant: Uuid,
    actor: Uuid,
    selected: RuntimeSnapshot,
    cookie: String,
    secret: Option<tempfile::NamedTempFile>,
}
async fn command<M: Mutation>(h: &Harness, tenant: Uuid, input: M::Input) -> M::Output {
    h.server
        .cells()
        .unwrap()
        .command::<M>(
            Address::Tenant(tenant),
            crate::app::mutation_identity().unwrap(),
            input,
        )
        .await
        .unwrap()
        .output
}
impl Fixture {
    async fn new(confidential: bool) -> Self {
        let h = Harness::new(false).await;
        let cookie = h.login().await;
        let actor = h.account_id("alice-id").await;
        let tenant = Uuid::now_v7();
        let connection = Uuid::now_v7();
        let cells = h.server.cells().unwrap();
        cells.initialize(Address::Tenant(tenant)).await.unwrap();
        command::<tenant::Bootstrap>(
            &h,
            tenant,
            tenant::BootstrapInput {
                actor,
                name: "Logout qualification customer".into(),
            },
        )
        .await;
        cells
            .command::<ClaimConnection>(
                Address::Directory,
                crate::app::mutation_identity().unwrap(),
                ConnectionClaim {
                    connection,
                    owner: Owner::Tenant { tenant },
                },
            )
            .await
            .unwrap();
        let secret = confidential.then(|| {
            let file = tempfile::NamedTempFile::new().unwrap();
            std::fs::write(file.path(), "fixture-only-secret").unwrap();
            file
        });
        h.provider
            .confidential
            .store(confidential, Ordering::SeqCst);
        let client = ClientConfig::Oidc {
            issuer: h.provider.issuer.clone(),
            client_id: format!("tenant-logout-{connection}"),
            client_secret_file: secret.as_ref().map(|file| file.path().to_owned()),
        };
        let result = command::<connections::SetDraft>(
            &h,
            tenant,
            connections::ChangeDraft {
                actor,
                connection,
                expected_version: 0,
                name: "Actual customer OIDC".into(),
                client: client.clone(),
            },
        )
        .await;
        assert!(matches!(result, tenant::Change::Applied(_)));
        let candidate = cells
            .query::<qualification::GetTestCandidate>(
                Address::Tenant(tenant),
                None,
                connections::DraftKey { actor, connection },
            )
            .await
            .unwrap()
            .output
            .unwrap();
        let auth = h.server.auth.as_ref().unwrap();
        let selected = provider::resolve_connection_test(
            connection,
            Owner::Tenant { tenant },
            &client,
            &auth.config.public_url,
            &auth.cursor_key(),
        )
        .await
        .unwrap();
        let nonce = Nonce::new_random();
        let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
        let destination = selected
            .begin(&CsrfToken::new_random(), &nonce, &challenge)
            .unwrap();
        let response = h.http.get(destination).send().await.unwrap();
        let callback = url::Url::parse(response.headers()["location"].to_str().unwrap()).unwrap();
        let values = callback.query_pairs().collect::<BTreeMap<_, _>>();
        selected
            .snapshot()
            .validate_authorization_response(values.get("iss").map(|v| v.as_ref()))
            .unwrap();
        let evidence = selected
            .finish(&values["code"], &nonce, verifier)
            .await
            .unwrap();
        let test = Uuid::now_v7();
        let qualification::Outcome::Applied(status) = command::<qualification::RecordTest>(
            &h,
            tenant,
            qualification::RecordTestInput {
                actor,
                connection,
                expected_version: candidate.qualification_version,
                expected_draft_version: candidate.draft.version,
                expected_operator_version: candidate.operator_version,
                expected_operator_incarnation: candidate.operator_incarnation,
                test,
                evidence,
                reason: "Qualify signed customer logout using actual OAuth".into(),
            },
        )
        .await
        else {
            panic!("Actual OAuth test was not recorded")
        };
        let approved = auth
            .approve_tenant_sso_connection(
                tenant,
                lifecycle::ApproveInput {
                    actor,
                    connection,
                    expected_version: status.version,
                    expected_draft_version: candidate.draft.version,
                    expected_operator_version: candidate.operator_version,
                    expected_operator_incarnation: candidate.operator_incarnation,
                    test,
                    reason: "Approve exact tested customer OIDC application".into(),
                },
            )
            .await
            .unwrap();
        assert!(matches!(approved, lifecycle::Outcome::Applied(_)));
        let selected = cells
            .query::<GetRuntime>(Address::Tenant(tenant), None, connection)
            .await
            .unwrap()
            .output
            .unwrap();
        Self {
            h,
            tenant,
            actor,
            selected,
            cookie,
            secret,
        }
    }
    fn claims(&self) -> Value {
        let now = now_epoch().unwrap();
        let ClientConfig::Oidc { client_id, .. } = &self.selected.evidence.client else {
            panic!("Tenant fixture requires OIDC")
        };
        json!({"iss":self.h.provider.issuer,"aud":client_id,"iat":now,"exp":now+300,"jti":Uuid::now_v7().to_string(),"sub":"alice-id","events":{EVENT:{}}})
    }
    fn signed(&self, claims: &Value) -> String {
        let mut header = Header::new(Algorithm::EdDSA);
        header.kid = Some("one".into());
        header.typ = Some("logout+jwt".into());
        jsonwebtoken::encode(
            &header,
            claims,
            &EncodingKey::from_ed_pem(KEY_ONE.as_bytes()).unwrap(),
        )
        .unwrap()
    }
    async fn audit(&self) -> Vec<crate::cells::tenant::sso::source::SourceEvent> {
        self.h
            .server
            .cells()
            .unwrap()
            .query::<crate::cells::tenant::sso::source::ListSourceAudit>(
                Address::Tenant(self.tenant),
                None,
                crate::cells::tenant::sso::source::AuditQuery {
                    actor: self.actor,
                    after: None,
                },
            )
            .await
            .unwrap()
            .output
            .items
    }
    async fn revision(&self) -> u64 {
        self.h
            .server
            .cells()
            .unwrap()
            .query::<GetDirectoryRevision>(Address::Directory, None, ())
            .await
            .unwrap()
            .output
    }
    async fn submit(&self, claims: &Value) -> Result<(), AuthError> {
        process(
            self.h.server.auth.as_ref().unwrap(),
            self.tenant,
            self.selected.connection,
            &self.signed(claims),
        )
        .await
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn signed_subject_sid_and_intersection_retire_only_exact_tenant_sources_and_replay_after_reopen()
 {
    let f = Fixture::new(false).await;
    let before = f.revision().await;
    let auth = f.h.server.auth.as_ref().unwrap();
    let mut subject = f.claims();
    subject["unrelated_extension"] = json!({"ignored":true});
    f.submit(&subject).await.unwrap();
    let first = f.audit().await;
    assert_eq!(first.len(), 1);
    assert_eq!(
        first[0].target,
        LogoutTarget::Subject {
            identity: IdentityKey {
                issuer: f.h.provider.issuer.clone(),
                subject: "alice-id".into()
            }
        }
    );
    let restored = auth
        .replica(
            f.h.server.catalog.as_ref().unwrap().root(),
            f.h.server.cells().unwrap(),
        )
        .await
        .unwrap();
    process(
        &restored,
        f.tenant,
        f.selected.connection,
        &f.signed(&subject),
    )
    .await
    .unwrap();
    assert_eq!(f.audit().await, first);
    let mut conflict = subject.clone();
    conflict["sub"] = json!("different-subject");
    assert!(matches!(f.submit(&conflict).await, Err(AuthError::Invalid)));
    assert_eq!(f.audit().await, first);
    let mut sid = f.claims();
    sid.as_object_mut().unwrap().remove("sub");
    sid["sid"] = json!("unseen-provider-session");
    f.submit(&sid).await.unwrap();
    let expected = provider::tenant_sid(
        f.tenant,
        f.selected.connection,
        &f.selected.evidence.client,
        "unseen-provider-session",
        &auth.cursor_key(),
    )
    .unwrap();
    assert_eq!(
        f.audit().await[1].target,
        LogoutTarget::Sid {
            sid: expected,
            identity: None
        }
    );
    let mut intersection = f.claims();
    intersection["sub"] = json!("unregistered-subject");
    intersection["sid"] = json!("unseen-provider-session");
    f.submit(&intersection).await.unwrap();
    assert_eq!(
        f.audit().await[2].target,
        LogoutTarget::Sid {
            sid: expected,
            identity: Some(IdentityKey {
                issuer: f.h.provider.issuer.clone(),
                subject: "unregistered-subject".into()
            })
        }
    );
    assert_eq!(f.revision().await, before);
    assert_eq!(
        f.h.json("/api/session", &f.cookie).await["authenticated"],
        true
    );
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn invalid_logout_claims_or_keys_have_no_native_source_or_directory_effects() {
    let f = Fixture::new(false).await;
    let now = now_epoch().unwrap();
    let before = f.revision().await;
    let base = f.claims();
    verify(
        f.h.server.auth.as_ref().unwrap(),
        f.tenant,
        &f.selected,
        &f.signed(&base),
    )
    .await
    .unwrap();
    let mut denied = Vec::new();
    for key in ["iss", "aud", "iat", "exp", "jti", "events", "sub"] {
        let mut value = base.clone();
        value.as_object_mut().unwrap().remove(key);
        denied.push(value);
    }
    for extra in [
        json!({"nonce":null}),
        json!({"nonce":"not-allowed"}),
        json!({"sub":null,"sid":"valid-session"}),
        json!({"sub":23,"sid":"valid-session"}),
        json!({"sub":""}),
        json!({"sid":null}),
        json!({"sid":false}),
        json!({"sid":""}),
        json!({"sid":"line\nbreak"}),
        json!({"exp":null}),
        json!({"exp":now-1}),
        json!({"iat":null}),
        json!({"iat":now+600}),
        json!({"iat":now-600,"exp":now+300}),
        json!({"iat":now+30,"exp":now+20}),
        json!({"jti":""}),
        json!({"iss":"https://other.example"}),
        json!({"aud":"another-application"}),
        json!({"events":{EVENT:null}}),
        json!({"events":{}}),
        json!({"events":null}),
    ] {
        let mut value = base.clone();
        value
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        denied.push(value);
    }
    for (index, value) in denied.iter().enumerate() {
        assert!(
            matches!(
                f.submit(value).await,
                Err(AuthError::Invalid | AuthError::Verification(_))
            ),
            "unexpected malformed logout result for case {index}"
        );
        assert!(f.audit().await.is_empty());
    }
    let mut header = Header::new(Algorithm::EdDSA);
    header.kid = Some("one".into());
    header.typ = Some("logout+jwt".into());
    let wrong = jsonwebtoken::encode(
        &header,
        &base,
        &EncodingKey::from_ed_pem(KEY_TWO.as_bytes()).unwrap(),
    )
    .unwrap();
    assert!(matches!(
        process(
            f.h.server.auth.as_ref().unwrap(),
            f.tenant,
            f.selected.connection,
            &wrong
        )
        .await,
        Err(AuthError::Verification(_))
    ));
    let headers: [fn(&mut Header); 3] = [
        |header| header.kid = None,
        |header| header.typ = Some("JWT".into()),
        |header| header.crit = Some(vec!["unsupported".into()]),
    ];
    for alter in headers {
        let mut denied_header = header.clone();
        alter(&mut denied_header);
        let token = jsonwebtoken::encode(
            &denied_header,
            &base,
            &EncodingKey::from_ed_pem(KEY_ONE.as_bytes()).unwrap(),
        )
        .unwrap();
        assert!(matches!(
            process(
                f.h.server.auth.as_ref().unwrap(),
                f.tenant,
                f.selected.connection,
                &token
            )
            .await,
            Err(AuthError::Invalid)
        ));
    }
    for mode in ["ambiguous-logout-key", "wrong-logout-key-operation"] {
        *f.h.provider.mode.lock().await = mode.into();
        assert!(f.submit(&base).await.is_err());
    }
    assert!(f.audit().await.is_empty());
    assert_eq!(f.revision().await, before);
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn logout_public_keys_survive_secret_mount_removal_and_native_runtime_changes_fence_captured_tokens()
 {
    let f = Fixture::new(true).await;
    let auth = f.h.server.auth.as_ref().unwrap();
    std::fs::remove_file(f.secret.as_ref().unwrap().path()).unwrap();
    f.submit(&f.claims()).await.unwrap();
    let input = verify(auth, f.tenant, &f.selected, &f.signed(&f.claims()))
        .await
        .unwrap();
    let lifecycle =
        f.h.server
            .cells()
            .unwrap()
            .query::<lifecycle::GetConnectionLifecycle>(
                Address::Tenant(f.tenant),
                None,
                connections::DraftKey {
                    actor: f.actor,
                    connection: f.selected.connection,
                },
            )
            .await
            .unwrap()
            .output
            .unwrap();
    let operator =
        f.h.server
            .cells()
            .unwrap()
            .query::<tenant::GetAccount>(
                Address::Tenant(f.tenant),
                None,
                tenant::AccountKey {
                    actor: f.actor,
                    account: f.actor,
                },
            )
            .await
            .unwrap()
            .output
            .unwrap();
    command::<lifecycle::DisableConnection>(
        &f.h,
        f.tenant,
        lifecycle::DisableInput {
            actor: f.actor,
            connection: f.selected.connection,
            expected_version: lifecycle.version,
            expected_operator_version: operator.version,
            expected_operator_incarnation: operator.incarnation,
            reason: "Stop the tested source before native logout admission".into(),
        },
    )
    .await;
    assert!(matches!(
        apply(auth, f.tenant, &f.selected, input).await,
        Err(AuthError::Disabled)
    ));
    assert_eq!(f.audit().await.len(), 1);
    f.h.close().await;
}
