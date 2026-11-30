use super::super::*;
use crate::{
    auth::connections::{
        ClientConfig, EffectiveEndpoints, OidcTokenAuth, ProtocolCapabilities, TestEvidence,
    },
    cells::{
        Address, CellClient,
        application::{Mutation, Read},
        directory::{
            connections::{ClaimConnection, ClaimOutcome, ConnectionClaim, Owner},
            identities::{self, Binding},
        },
    },
    tests::auth,
};
use crab_storage::Store;
use std::{
    ops::Deref,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

pub(super) const DAY: u64 = 86_400;
pub(super) struct TenantAuthority {
    pub tenant: Uuid,
    pub connection: Uuid,
    pub binding: Binding,
    pub parent: ParentSession,
    pub sso: AuthorizationReference,
}
pub(super) struct Fixture {
    pub auth: auth::Fixture,
    pub client: Arc<CellClient>,
    pub alice: Uuid,
    pub bob: Uuid,
    authority: TenantAuthority,
}
impl Deref for Fixture {
    type Target = TenantAuthority;
    fn deref(&self) -> &Self::Target {
        &self.authority
    }
}
pub(super) async fn write_at<C: Mutation>(
    client: &CellClient,
    address: Address,
    input: C::Input,
) -> C::Output {
    client
        .command::<C>(address, crate::app::mutation_identity().unwrap(), input)
        .await
        .unwrap()
        .output
}
pub(super) async fn read_at<Q: Read>(
    client: &CellClient,
    address: Address,
    input: Q::Input,
) -> Q::Output {
    client
        .query::<Q>(address, None, input)
        .await
        .unwrap()
        .output
}
impl Fixture {
    pub async fn new() -> Self {
        Self::configured(600, true).await
    }
    pub async fn with_parent_lifetime(seconds: u64) -> Self {
        Self::configured(seconds, true).await
    }
    pub async fn without_policy() -> Self {
        Self::configured(600, false).await
    }
    async fn configured(seconds: u64, personal_policy: bool) -> Self {
        let auth =
            auth::Fixture::new(Store::new(Arc::new(object_store::memory::InMemory::new()))).await;
        let client = Arc::clone(&auth.runtime.client);
        let authority = setup(&auth, seconds, personal_policy).await;
        Self {
            alice: auth.alice.account,
            bob: auth.bob.account,
            auth,
            client,
            authority,
        }
    }
    pub fn now() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
    }
    pub async fn add_tenant(&self) -> TenantAuthority {
        setup(&self.auth, 600, true).await
    }
    pub async fn write<C: Mutation>(&self, input: C::Input) -> C::Output {
        write_at::<C>(&self.client, Address::Tenant(self.tenant), input).await
    }
    pub async fn policy(&self) -> Policy {
        read_at::<policy::GetPersonalPolicy>(
            &self.client,
            Address::Tenant(self.tenant),
            Caller { actor: self.alice },
        )
        .await
        .unwrap()
    }
    pub fn capture(&self, credential: PersonalCredential) -> CredentialCapture {
        let now = Self::now();
        // The native boundary receives a trusted driver's opaque record witness.
        // This models its value, not AuthStore, secret or transport verification.
        CredentialCapture {
            credential,
            account: self.alice,
            identity: self.parent.identity.clone(),
            created_at: now - 1,
            expires_at: now + 90 * DAY,
            account_revision: 1,
            provisioning_revision: 1,
            repository_ceiling: Some(RepositoryAccess::Admin),
            organization_read: matches!(credential, PersonalCredential::PersonalToken { .. }),
            authority: [8; 32],
        }
    }
    pub fn candidate_input(
        &self,
        credential: CredentialCapture,
        ceiling: RepositoryAccess,
        expires_at: u64,
    ) -> CandidateInput {
        CandidateInput {
            actor: self.alice,
            request: Uuid::now_v7(),
            authorization: Uuid::now_v7(),
            parent: self.parent.clone(),
            sso: self.sso.clone(),
            credential,
            ceiling,
            expires_at,
        }
    }
    pub async fn candidate(
        &self,
        credential: CredentialCapture,
        ceiling: RepositoryAccess,
        expires_at: u64,
    ) -> CredentialCandidate {
        read_at::<GetCredentialCandidate>(
            &self.client,
            Address::Tenant(self.tenant),
            self.candidate_input(credential, ceiling, expires_at),
        )
        .await
        .unwrap()
    }
    pub async fn authorize(&self, candidate: CredentialCandidate) -> personal::Summary {
        let personal::Outcome::Applied(value) = self
            .write::<personal::AuthorizeCredential>(personal::AuthorizeInput {
                actor: self.alice,
                candidate,
                reason: "Approve this exact personal credential with bounded Tenant authority"
                    .into(),
            })
            .await
        else {
            panic!("personal approval was not applied")
        };
        value
    }
    pub async fn selected(&self, credential: CredentialCapture) -> Option<personal::Reference> {
        read_at::<personal::GetCredentialAuthorization>(
            &self.client,
            Address::Tenant(self.tenant),
            personal::UseInput {
                actor: self.alice,
                credential,
            },
        )
        .await
    }
    pub async fn close(&self) {
        self.auth.close().await;
    }
}

async fn setup(
    auth: &auth::Fixture,
    parent_lifetime: u64,
    personal_policy: bool,
) -> TenantAuthority {
    let client = &auth.runtime.client;
    let alice = auth.alice.account;
    let tenant = Uuid::now_v7();
    let target = Address::Tenant(tenant);
    client.initialize(target).await.unwrap();
    assert!(matches!(
        write_at::<Bootstrap>(
            client,
            target,
            BootstrapInput {
                actor: alice,
                name: "Personal credential Tenant".into()
            }
        )
        .await,
        Change::Applied(_)
    ));
    assert!(matches!(
        write_at::<SetAccount>(
            client,
            target,
            AccountChange {
                actor: alice,
                account: auth.bob.account,
                expected_version: 0,
                active: true,
                administrator: false
            }
        )
        .await,
        Change::Applied(_)
    ));
    let connection = Uuid::now_v7();
    assert_eq!(
        write_at::<ClaimConnection>(
            client,
            Address::Directory,
            ConnectionClaim {
                connection,
                owner: Owner::Tenant { tenant }
            }
        )
        .await,
        ClaimOutcome::Created
    );
    let config = ClientConfig::Oidc {
        issuer: "https://work.example".into(),
        client_id: format!("work-{connection}"),
        client_secret_file: None,
    };
    assert!(matches!(
        write_at::<connections::SetDraft>(
            client,
            target,
            connections::ChangeDraft {
                actor: alice,
                connection,
                expected_version: 0,
                name: "Work OIDC".into(),
                client: config.clone()
            }
        )
        .await,
        Change::Applied(_)
    ));
    let application =
        crate::cells::directory::connections::oidc_applications::Application::from_client(&config)
            .unwrap()
            .unwrap();
    let evidence = TestEvidence {
        client: config,
        callback: format!("https://git.example/auth/connections/{connection}/callback"),
        secret_version: None,
        endpoints: EffectiveEndpoints::Oidc {
            authorization_url: "https://work.example/authorize".into(),
            token_url: "https://work.example/token".into(),
            jwks_url: "https://work.example/keys".into(),
        },
        capabilities: ProtocolCapabilities::Oidc {
            token_auth: OidcTokenAuth::None,
            groups_scope: false,
            can_sign_up: false,
            authorization_response_iss_parameter_supported: false,
        },
        network_evidence: [7; 32],
    };
    // Model the trusted provider driver's facts. The production HTTP suites earn
    // registration evidence through a real controlled code/token roundtrip.
    let qualification = read_at::<connections::qualification::GetTestCandidate>(
        client,
        target,
        connections::DraftKey {
            actor: alice,
            connection,
        },
    )
    .await
    .unwrap();
    let test = Uuid::now_v7();
    let connections::qualification::Outcome::Applied(tested) =
        write_at::<connections::qualification::RecordTest>(
            client,
            target,
            connections::qualification::RecordTestInput {
                actor: alice,
                connection,
                expected_version: qualification.qualification_version,
                expected_draft_version: qualification.draft.version,
                expected_operator_version: qualification.operator_version,
                expected_operator_incarnation: qualification.operator_incarnation,
                test,
                evidence,
                reason: "Record modeled provider qualification at the native boundary".into(),
            },
        )
        .await
    else {
        panic!("Tenant test was not applied")
    };
    // Private registration qualifies a distinct application after its earned
    // native test. This is actual Directory state, not an invented ready row.
    assert!(matches!(
        write_at::<crate::cells::directory::connections::oidc_applications::Reserve>(
            client,
            Address::Directory,
            crate::cells::directory::connections::oidc_applications::Input {
                actor: alice,
                connection,
                owner: Owner::Tenant { tenant },
                application,
                reason: "Reserve this exact tested Tenant application".into(),
            },
        )
        .await,
        crate::cells::directory::connections::oidc_applications::Outcome::Applied(_)
    ));
    assert!(matches!(
        write_at::<connections::runtime::ApproveConnection>(
            client,
            target,
            connections::runtime::ApproveInput {
                actor: alice,
                connection,
                expected_version: tested.version,
                expected_draft_version: 1,
                expected_operator_version: 1,
                expected_operator_incarnation: 1,
                test,
                reason: "Approve explicitly tested Tenant OIDC".into()
            }
        )
        .await,
        connections::runtime::Outcome::Applied(_)
    ));
    assert!(matches!(
        write_at::<sso::policy::SetPolicy>(
            client,
            target,
            sso::policy::SetPolicyInput {
                actor: alice,
                expected_version: 0,
                expected_operator_version: 1,
                expected_operator_incarnation: 1,
                max_auth_age_secs: 600,
                connections: vec![sso::policy::ConnectionRule {
                    connection,
                    test,
                    requirement: sso::AssuranceRequirement::SignedAuthentication
                }],
                reason: "Require this exact age-bounded Tenant SSO proof".into()
            }
        )
        .await,
        Change::Applied(_)
    ));
    let identities::Outcome::Applied(binding) = write_at::<identities::OperatorSetBinding>(
        client,
        Address::Directory,
        identities::OperatorChange {
            actor: alice,
            connection_version: 1,
            account: alice,
            identity: identities::Identity {
                connection,
                identity: crate::cells::directory::IdentityKey {
                    issuer: "https://work.example".into(),
                    subject: "alice-at-work".into(),
                },
            },
            expected_version: 0,
            active: true,
            reason: "Audited fixed binding to an existing account".into(),
        },
    )
    .await
    else {
        panic!("Tenant fixed binding was not applied")
    };
    if personal_policy {
        assert!(matches!(
            write_at::<policy::SetPersonalPolicy>(
                client,
                target,
                policy::SetPolicyInput {
                    actor: alice,
                    expected_version: 0,
                    expected_operator_version: 1,
                    expected_operator_incarnation: 1,
                    personal_tokens: Some(policy::Rule {
                        max_lifetime_secs: 90 * DAY,
                        ceiling: RepositoryAccess::Admin
                    }),
                    s3_keys: Some(policy::Rule {
                        max_lifetime_secs: 90 * DAY,
                        ceiling: RepositoryAccess::Admin
                    }),
                    reason: "Explicit personal credential family policy".into()
                }
            )
            .await,
            Change::Applied(_)
        ));
    }
    let now = Fixture::now();
    // Only opaque browser proof is modeled. Platform source preparation and
    // fixed account/binding/runtime owners above are actual native state.
    let parent = ParentSession {
        account: alice,
        key: [1; 32],
        digest: [2; 32],
        identity: crate::auth::IdentityContext::new(
            &auth.snapshot,
            auth.source.clone(),
            &auth.alice,
        )
        .unwrap(),
        expires_at: now + parent_lifetime,
        account_revision: 1,
        provisioning_revision: 1,
    };
    let candidate = read_at::<sso::GetSsoCandidate>(
        client,
        target,
        sso::CandidateInput {
            actor: alice,
            request: Uuid::now_v7(),
            authorization: Uuid::now_v7(),
            connection,
            parent: parent.clone(),
            binding: binding.clone(),
        },
    )
    .await
    .unwrap();
    let authorization = candidate.authorization;
    assert!(matches!(
        write_at::<sso::authorizations::AuthorizeSession>(
            client,
            target,
            sso::authorizations::AuthorizeSessionInput {
                actor: alice,
                candidate,
                evidence: sso::SsoEvidence {
                    auth_time: now,
                    verified_at: now,
                    expires_at: now + parent_lifetime.min(500),
                    acr: None,
                    sid: Some([9; 32])
                },
                proof: [3; 32]
            }
        )
        .await,
        sso::authorizations::Outcome::Applied(_)
    ));
    let sso = read_at::<sso::authorizations::GetSessionAuthorization>(
        client,
        target,
        sso::authorizations::SessionKey {
            actor: alice,
            parent: parent.clone(),
        },
    )
    .await
    .unwrap()
    .authorization;
    assert_eq!(sso.authorization, authorization);
    TenantAuthority {
        tenant,
        connection,
        binding,
        parent,
        sso,
    }
}
