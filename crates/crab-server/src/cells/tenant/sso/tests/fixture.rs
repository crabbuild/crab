use super::super::*;
use crate::{
    app::mutation_identity,
    auth::{
        IdentityContext, IdentitySource,
        connections::{
            ClientConfig, EffectiveEndpoints, OidcTokenAuth, ProtocolCapabilities, TestEvidence,
        },
    },
    cells::{
        Address, CellClient,
        application::Mutation,
        directory::{
            RegisterAccounts,
            connections::{
                ClaimConnection, ClaimOutcome, ConnectionClaim,
                platform::{self, lifecycle},
            },
            identities::{self, preparation},
        },
        runtime,
    },
};
use std::{
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

pub(super) struct Fixture {
    pub client: Arc<CellClient>,
    pub tenant: Uuid,
    pub alice: Uuid,
    pub bob: Uuid,
    pub connection: Uuid,
    pub binding: Binding,
    pub parent: ParentSession,
    local: tempfile::TempDir,
    running: Option<runtime::RunningCells>,
}

async fn directory<C: Mutation>(client: &CellClient, input: C::Input) -> C::Output {
    client
        .command::<C>(Address::Directory, mutation_identity().unwrap(), input)
        .await
        .unwrap()
        .output
}

pub(super) fn evidence(client: ClientConfig, connection: Uuid) -> TestEvidence {
    let issuer = url::Url::parse(client.issuer()).unwrap();
    // Native tests model the trusted driver's verified registration facts. Real
    // mounted-secret and OAuth/OIDC proof is earned by the separate HTTP driver.
    TestEvidence {
        client,
        callback: format!("https://crab.test/auth/connections/{connection}/callback"),
        secret_version: None,
        endpoints: EffectiveEndpoints::Oidc {
            authorization_url: issuer.join("authorize").unwrap().to_string(),
            token_url: issuer.join("token").unwrap().to_string(),
            jwks_url: issuer.join("keys").unwrap().to_string(),
        },
        capabilities: ProtocolCapabilities::Oidc {
            token_auth: OidcTokenAuth::None,
            groups_scope: false,
            can_sign_up: false,
            authorization_response_iss_parameter_supported: true,
        },
        network_evidence: [7; 32],
    }
}

impl Fixture {
    pub async fn new() -> Self {
        let local = tempfile::tempdir().unwrap();
        let running = runtime::test_node(local.path(), "127.0.0.1:8788".parse().unwrap()).await;
        let client = Arc::clone(&running.client);
        client.initialize(Address::Directory).await.unwrap();
        let original_client = ClientConfig::Oidc {
            issuer: "https://platform.test".into(),
            client_id: "platform".into(),
            client_secret_file: None,
        };
        let accounts = directory::<RegisterAccounts>(
            &client,
            vec![
                IdentityKey {
                    issuer: original_client.issuer().into(),
                    subject: "alice".into(),
                },
                IdentityKey {
                    issuer: original_client.issuer().into(),
                    subject: "bob".into(),
                },
            ],
        )
        .await;
        let (alice, bob) = (accounts[0], accounts[1]);
        let original = Uuid::now_v7();
        assert!(matches!(
            directory::<platform::SetDraft>(
                &client,
                platform::Change {
                    actor: alice,
                    connection: original,
                    expected_version: 0,
                    name: "Platform sign-in".into(),
                    client: original_client.clone(),
                    reason: "Prepare native parent-session authority".into(),
                }
            )
            .await,
            platform::Outcome::Applied(_)
        ));
        let original_test = Uuid::now_v7();
        let lifecycle::Outcome::Applied(tested) = directory::<lifecycle::RecordTest>(
            &client,
            lifecycle::RecordTestInput {
                actor: alice,
                connection: original,
                expected_version: 0,
                expected_draft_version: 1,
                test: original_test,
                evidence: evidence(original_client.clone(), original),
                reason: "Qualify native Platform registration".into(),
            },
        )
        .await
        else {
            panic!("Platform test was not applied")
        };
        assert!(matches!(
            directory::<lifecycle::Activate>(
                &client,
                lifecycle::ActivateInput {
                    actor: alice,
                    connection: original,
                    expected_version: tested.version,
                    test: original_test,
                    reason: "Activate native Platform registration".into(),
                }
            )
            .await,
            lifecycle::Outcome::Applied(_)
        ));
        let platform = client
            .query::<lifecycle::GetRuntime>(Address::Directory, None, original)
            .await
            .unwrap()
            .output
            .unwrap();
        let preparation::Outcome::Applied(progress) = directory::<preparation::Prepare>(
            &client,
            preparation::Input {
                connection: original,
                connection_version: 1,
                client: original_client,
                actor: alice,
                reason: "Prepare the exact retained Platform identities".into(),
            },
        )
        .await
        else {
            panic!("Original preparation was not applied")
        };
        assert!(progress.complete);
        let original_binding = client
            .query::<identities::LookupIdentity>(
                Address::Directory,
                None,
                identities::Identity {
                    connection: original,
                    identity: IdentityKey {
                        issuer: platform.evidence.client.issuer().into(),
                        subject: "alice".into(),
                    },
                },
            )
            .await
            .unwrap()
            .output
            .unwrap();
        let identity = IdentityContext::new(
            &platform,
            IdentitySource::for_connection(&platform, &progress).unwrap(),
            &original_binding,
        )
        .unwrap();
        let tenant = Uuid::now_v7();
        client.initialize(Address::Tenant(tenant)).await.unwrap();
        assert!(matches!(
            client
                .command::<Bootstrap>(
                    Address::Tenant(tenant),
                    mutation_identity().unwrap(),
                    BootstrapInput {
                        actor: alice,
                        name: "Native SSO tenant".into(),
                    }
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
                        actor: alice,
                        account: bob,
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
            directory::<ClaimConnection>(
                &client,
                ConnectionClaim {
                    connection,
                    owner: Owner::Tenant { tenant }
                }
            )
            .await,
            ClaimOutcome::Created
        );
        assert!(matches!(
            client
                .command::<connections::SetDraft>(
                    Address::Tenant(tenant),
                    mutation_identity().unwrap(),
                    connections::ChangeDraft {
                        actor: alice,
                        connection,
                        expected_version: 0,
                        name: "Tenant SSO".into(),
                        client: ClientConfig::Oidc {
                            issuer: "https://tenant.test".into(),
                            client_id: "tenant".into(),
                            client_secret_file: None
                        },
                    }
                )
                .await
                .unwrap()
                .output,
            Change::Applied(_)
        ));
        let identities::Outcome::Applied(binding) = directory::<identities::OperatorSetBinding>(
            &client,
            identities::OperatorChange {
                actor: alice,
                connection_version: 1,
                account: alice,
                identity: identities::Identity {
                    connection,
                    identity: IdentityKey {
                        issuer: "https://tenant.test".into(),
                        subject: "alice-at-work".into(),
                    },
                },
                expected_version: 0,
                active: true,
                reason: "Audited fixed mapping to the existing Platform account".into(),
            },
        )
        .await
        else {
            panic!("Tenant binding was not applied")
        };
        // The native boundary cannot attest an HTTP session. Model only its
        // opaque commitment/revision pins; Directory/runtime ownership above is real.
        let parent = ParentSession {
            account: alice,
            key: [1; 32],
            digest: [2; 32],
            identity,
            expires_at: Self::now() + 600,
            account_revision: 1,
            provisioning_revision: 1,
        };
        let fixture = Self {
            client,
            tenant,
            alice,
            bob,
            connection,
            binding,
            parent,
            local,
            running: Some(running),
        };
        let receipt = fixture.record_test().await;
        let state = fixture.lifecycle().await;
        use crate::cells::directory::connections::oidc_applications::{self, Application};
        assert!(matches!(
            directory::<oidc_applications::Reserve>(
                &fixture.client,
                oidc_applications::Input {
                    actor: alice,
                    connection,
                    owner: Owner::Tenant { tenant },
                    application: Application::from_client(&receipt.draft.client)
                        .unwrap()
                        .unwrap(),
                    reason: "Native fixture models the trusted approved app reservation".into(),
                }
            )
            .await,
            oidc_applications::Outcome::Applied(_)
        ));
        let state = fixture.lifecycle().await;
        assert!(matches!(
            fixture
                .write::<connections::runtime::ApproveConnection>(
                    connections::runtime::ApproveInput {
                        actor: alice,
                        connection,
                        expected_version: state.version,
                        expected_draft_version: receipt.draft.version,
                        expected_operator_version: 1,
                        expected_operator_incarnation: 1,
                        test: receipt.id,
                        reason: "Approve the earned native SSO registration".into(),
                    }
                )
                .await,
            connections::runtime::Outcome::Applied(_)
        ));
        assert!(matches!(
            fixture
                .write::<policy::SetPolicy>(policy::SetPolicyInput {
                    actor: alice,
                    expected_version: 0,
                    expected_operator_version: 1,
                    expected_operator_incarnation: 1,
                    max_auth_age_secs: 600,
                    connections: vec![policy::ConnectionRule {
                        connection,
                        test: receipt.id,
                        requirement: AssuranceRequirement::SignedAuthentication
                    }],
                    reason: "Explicitly approve this test for age-bounded SSO".into(),
                })
                .await,
            Change::Applied(_)
        ));
        fixture
    }

    pub fn now() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
    }

    pub async fn write<C: Mutation>(&self, input: C::Input) -> C::Output {
        self.client
            .command::<C>(
                Address::Tenant(self.tenant),
                mutation_identity().unwrap(),
                input,
            )
            .await
            .unwrap()
            .output
    }

    pub async fn lifecycle(&self) -> connections::runtime::Lifecycle {
        self.client
            .query::<connections::runtime::GetConnectionLifecycle>(
                Address::Tenant(self.tenant),
                None,
                connections::DraftKey {
                    actor: self.alice,
                    connection: self.connection,
                },
            )
            .await
            .unwrap()
            .output
            .unwrap()
    }

    pub async fn policy(&self) -> policy::Policy {
        self.client
            .query::<policy::GetPolicy>(
                Address::Tenant(self.tenant),
                None,
                Caller { actor: self.alice },
            )
            .await
            .unwrap()
            .output
            .unwrap()
    }

    pub async fn record_test(&self) -> connections::qualification::TestReceipt {
        let candidate = self
            .client
            .query::<connections::qualification::GetTestCandidate>(
                Address::Tenant(self.tenant),
                None,
                connections::DraftKey {
                    actor: self.alice,
                    connection: self.connection,
                },
            )
            .await
            .unwrap()
            .output
            .unwrap();
        let id = Uuid::now_v7();
        assert!(matches!(
            self.write::<connections::qualification::RecordTest>(
                connections::qualification::RecordTestInput {
                    actor: self.alice,
                    connection: self.connection,
                    expected_version: candidate.qualification_version,
                    expected_draft_version: candidate.draft.version,
                    expected_operator_version: candidate.operator_version,
                    expected_operator_incarnation: candidate.operator_incarnation,
                    test: id,
                    evidence: evidence(candidate.draft.client, self.connection),
                    reason: "Record the exact native trusted-driver test result".into(),
                }
            )
            .await,
            connections::qualification::Outcome::Applied(_)
        ));
        self.client
            .query::<connections::qualification::GetTestReceipt>(
                Address::Tenant(self.tenant),
                None,
                connections::qualification::TestKey {
                    actor: self.alice,
                    connection: self.connection,
                    test: id,
                },
            )
            .await
            .unwrap()
            .output
            .unwrap()
    }

    pub async fn candidate(&self) -> SsoCandidate {
        self.client
            .query::<GetSsoCandidate>(
                Address::Tenant(self.tenant),
                None,
                CandidateInput {
                    actor: self.alice,
                    request: Uuid::now_v7(),
                    authorization: Uuid::now_v7(),
                    connection: self.connection,
                    parent: self.parent.clone(),
                    binding: self.binding.clone(),
                },
            )
            .await
            .unwrap()
            .output
            .unwrap()
    }

    pub fn input(&self, candidate: SsoCandidate) -> authorizations::AuthorizeSessionInput {
        let now = Self::now();
        authorizations::AuthorizeSessionInput {
            actor: candidate.parent.account,
            candidate,
            evidence: SsoEvidence {
                auth_time: now,
                acr: None,
                verified_at: now,
                expires_at: now + 500,
                sid: None,
            },
            proof: [3; 32],
        }
    }

    pub async fn restart(&mut self) {
        self.close().await;
        let running =
            runtime::test_node(self.local.path(), "127.0.0.1:8788".parse().unwrap()).await;
        self.client = Arc::clone(&running.client);
        self.running = Some(running);
    }

    pub async fn close(&mut self) {
        if let Some(running) = self.running.take() {
            runtime::finish_shutdown(
                running
                    .node
                    .shutdown(cellar::sdk::ShutdownMode::Preserve)
                    .await
                    .unwrap(),
            )
            .unwrap();
        }
    }
}
