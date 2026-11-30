use super::super::*;
use crate::{
    app::mutation_identity,
    auth::{
        connections::{
            ClientConfig, EffectiveEndpoints, OidcTokenAuth, ProtocolCapabilities, TestEvidence,
        },
        state::capture_parent,
    },
    cells::{
        application::Mutation,
        directory::{
            IdentityKey,
            connections::{ClaimConnection, ClaimOutcome, ConnectionClaim},
        },
        tenant::{
            AccountChange, Bootstrap, BootstrapInput, Change, SetAccount,
            connections::{self, qualification},
            sso::policy,
        },
    },
};
use crab_storage::Store;
use std::sync::Arc;

pub(super) struct Fixture {
    pub base: crate::tests::auth::Fixture,
    pub tenant: Uuid,
    pub connection: Uuid,
    pub binding: Binding,
    pub bob_binding: Binding,
    pub parent: ParentSession,
    pub bob_parent: ParentSession,
    pub test: Uuid,
}
impl Fixture {
    pub async fn new(earlier_platform_bindings: usize) -> Self {
        let base = crate::tests::auth::Fixture::new(Store::new(Arc::new(
            object_store::memory::InMemory::new(),
        )))
        .await;
        let tenant = Uuid::now_v7();
        let client = &base.runtime.client;
        // Populate real fixed Platform bindings before the later Tenant binding.
        // Pagination tests must scan them rather than inventing index rows.
        for i in 0..earlier_platform_bindings {
            crate::tests::auth::write::<identities::OperatorSetBinding>(
                client,
                identities::OperatorChange {
                    actor: base.alice.account,
                    connection_version: base.snapshot.draft_version,
                    account: base.alice.account,
                    identity: identities::Identity {
                        connection: base.snapshot.connection,
                        identity: IdentityKey {
                            issuer: base.snapshot.evidence.client.issuer().into(),
                            subject: format!("extra-platform-{i}"),
                        },
                    },
                    expected_version: 0,
                    active: true,
                    reason: "Populate the fixed own-account binding page".into(),
                },
            )
            .await;
        }
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        client.initialize(Address::Tenant(tenant)).await.unwrap();
        assert!(matches!(
            client
                .command::<Bootstrap>(
                    Address::Tenant(tenant),
                    mutation_identity().unwrap(),
                    BootstrapInput {
                        actor: base.alice.account,
                        name: "Driver SSO tenant".into()
                    },
                )
                .await
                .unwrap()
                .output,
            Change::Applied(_)
        ));
        assert!(matches!(
            client
                .command::<SetAccount>(
                    Address::Tenant(tenant),
                    mutation_identity().unwrap(),
                    AccountChange {
                        actor: base.alice.account,
                        account: base.bob.account,
                        expected_version: 0,
                        active: true,
                        administrator: false,
                    }
                )
                .await
                .unwrap()
                .output,
            Change::Applied(_)
        ));
        let connection = Uuid::now_v7();
        assert_eq!(
            crate::tests::auth::write::<ClaimConnection>(
                client,
                ConnectionClaim {
                    connection,
                    owner: Owner::Tenant { tenant }
                }
            )
            .await,
            ClaimOutcome::Created
        );
        let config = ClientConfig::Oidc {
            issuer: "https://tenant.invalid".into(),
            client_id: format!("tenant-driver-{connection}"),
            client_secret_file: None,
        };
        assert!(matches!(
            client
                .command::<connections::SetDraft>(
                    Address::Tenant(tenant),
                    mutation_identity().unwrap(),
                    connections::ChangeDraft {
                        actor: base.alice.account,
                        connection,
                        expected_version: 0,
                        name: "Tenant work identity".into(),
                        client: config.clone(),
                    }
                )
                .await
                .unwrap()
                .output,
            Change::Applied(_)
        ));
        let mut bindings = Vec::new();
        for (account, subject) in [
            (base.alice.account, "alice-work"),
            (base.bob.account, "bob-work"),
        ] {
            let identities::Outcome::Applied(binding) =
                crate::tests::auth::write::<identities::OperatorSetBinding>(
                    client,
                    identities::OperatorChange {
                        actor: base.alice.account,
                        connection_version: 1,
                        account,
                        identity: identities::Identity {
                            connection,
                            identity: IdentityKey {
                                issuer: config.issuer().into(),
                                subject: subject.into(),
                            },
                        },
                        expected_version: 0,
                        active: true,
                        reason: "Explicitly bind the existing account to its work identity".into(),
                    },
                )
                .await
            else {
                panic!("Fixed Tenant binding was not written")
            };
            bindings.push(binding);
        }
        let test = Uuid::now_v7();
        // Native/storage driver tests model provider registration facts only.
        // Real OAuth, secret and signed assurance qualification is separate.
        let application =
            crate::cells::directory::connections::oidc_applications::Application::from_client(
                &config,
            )
            .unwrap()
            .unwrap();
        let evidence = TestEvidence {
            client: config,
            callback: format!("https://git.example/auth/connections/{connection}/callback"),
            secret_version: None,
            endpoints: EffectiveEndpoints::Oidc {
                authorization_url: "https://tenant.invalid/authorize".into(),
                token_url: "https://tenant.invalid/token".into(),
                jwks_url: "https://tenant.invalid/keys".into(),
            },
            capabilities: ProtocolCapabilities::Oidc {
                token_auth: OidcTokenAuth::None,
                groups_scope: false,
                can_sign_up: false,
                authorization_response_iss_parameter_supported: false,
            },
            network_evidence: [13; 32],
        };
        assert!(matches!(
            client
                .command::<qualification::RecordTest>(
                    Address::Tenant(tenant),
                    mutation_identity().unwrap(),
                    qualification::RecordTestInput {
                        actor: base.alice.account,
                        connection,
                        expected_version: 1,
                        expected_draft_version: 1,
                        expected_operator_version: 1,
                        expected_operator_incarnation: 1,
                        test,
                        evidence,
                        reason: "Record modeled provider facts at the native test boundary".into(),
                    }
                )
                .await
                .unwrap()
                .output,
            qualification::Outcome::Applied(_)
        ));
        use crate::cells::directory::connections::oidc_applications;
        assert!(matches!(
            crate::tests::auth::write::<oidc_applications::Reserve>(
                client,
                oidc_applications::Input {
                    actor: base.alice.account,
                    connection,
                    owner: Owner::Tenant { tenant },
                    application,
                    reason: "Model trusted app reservation after the native earned receipt".into(),
                }
            )
            .await,
            oidc_applications::Outcome::Applied(_)
        ));
        assert!(matches!(
            client
                .command::<runtime::ApproveConnection>(
                    Address::Tenant(tenant),
                    mutation_identity().unwrap(),
                    runtime::ApproveInput {
                        actor: base.alice.account,
                        connection,
                        expected_version: 2,
                        expected_draft_version: 1,
                        expected_operator_version: 1,
                        expected_operator_incarnation: 1,
                        test,
                        reason: "Approve modeled registration for driver storage tests".into(),
                    }
                )
                .await
                .unwrap()
                .output,
            runtime::Outcome::Applied(_)
        ));
        assert!(matches!(
            client
                .command::<policy::SetPolicy>(
                    Address::Tenant(tenant),
                    mutation_identity().unwrap(),
                    policy::SetPolicyInput {
                        actor: base.alice.account,
                        expected_version: 0,
                        expected_operator_version: 1,
                        expected_operator_incarnation: 1,
                        max_auth_age_secs: 600,
                        connections: vec![policy::ConnectionRule {
                            connection,
                            test,
                            requirement: sso::AssuranceRequirement::SignedAuthentication
                        }],
                        reason: "Permit the exact earned native registration".into(),
                    }
                )
                .await
                .unwrap()
                .output,
            Change::Applied(_)
        ));
        let mut parents = Vec::new();
        for (subject, key) in [("alice", [51; 32]), ("bob", [52; 32])] {
            let session = base.session(subject, key);
            base.auth.store_session(session.clone()).await.unwrap();
            let revisions = base
                .auth
                .state
                .session_issuance(&session)
                .await
                .unwrap()
                .unwrap();
            parents.push(capture_parent(tenant, &session, revisions).unwrap());
        }
        Self {
            base,
            tenant,
            connection,
            binding: bindings.remove(0),
            bob_binding: bindings.remove(0),
            parent: parents.remove(0),
            bob_parent: parents.remove(0),
            test,
        }
    }
    pub async fn write<C: Mutation>(&self, input: C::Input) -> C::Output {
        self.base
            .runtime
            .client
            .command::<C>(
                Address::Tenant(self.tenant),
                mutation_identity().unwrap(),
                input,
            )
            .await
            .unwrap()
            .output
    }
    pub async fn candidate(&self, parent: &ParentSession, binding: Uuid) -> SsoCandidate {
        candidate(
            &self.base.auth,
            self.tenant,
            parent,
            Uuid::now_v7(),
            binding,
        )
        .await
        .unwrap()
    }
    pub async fn issue(&self, captured: SsoCandidate) -> authorizations::AuthorizationSummary {
        let now = crate::auth::now_epoch().unwrap();
        // Explicit trusted-verifier model, not a cryptographically earned proof.
        let result = self
            .write::<authorizations::AuthorizeSession>(authorizations::AuthorizeSessionInput {
                actor: captured.parent.account,
                candidate: captured,
                evidence: sso::SsoEvidence {
                    auth_time: now,
                    acr: None,
                    verified_at: now,
                    expires_at: now + 500,
                    sid: None,
                },
                proof: [19; 32],
            })
            .await;
        let authorizations::Outcome::Applied(value) = result else {
            panic!("Native modeled proof did not issue")
        };
        value
    }
}
