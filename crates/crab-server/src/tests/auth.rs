//! Real native identity authority for authentication persistence tests.
use crate::{
    AuthProvider, OidcConfig,
    auth::connections::{
        ClientConfig, EffectiveEndpoints, ProtocolCapabilities, RuntimeSnapshot, TestEvidence,
    },
    auth::{
        Authentication, AuthenticationEvidence, Identity, IdentitySource, Session, SessionContext,
    },
    cells::{
        Address, CellClient,
        application::Mutation,
        directory::{
            IdentityKey, RegisterAccounts,
            connections::platform::{self, lifecycle},
            identities::{self, preparation},
        },
        runtime::TestRuntime,
    },
    storage_root::StorageRoot,
};
use crab_storage::Store;
use std::{io::Write, sync::Arc};
use uuid::Uuid;

pub(crate) struct Fixture {
    pub auth: Authentication,
    pub state_key: Arc<tempfile::NamedTempFile>,
    pub runtime: Arc<TestRuntime>,
    pub snapshot: RuntimeSnapshot,
    pub source: IdentitySource,
    pub alice: identities::Binding,
    pub bob: identities::Binding,
    root: StorageRoot,
    config: OidcConfig,
}

pub(crate) async fn write<C: Mutation>(cells: &CellClient, input: C::Input) -> C::Output {
    cells
        .command::<C>(
            Address::Directory,
            crate::app::mutation_identity().unwrap(),
            input,
        )
        .await
        .unwrap()
        .output
}

async fn activate(cells: &CellClient, actor: Uuid, client: ClientConfig) -> RuntimeSnapshot {
    let issuer = url::Url::parse(client.issuer()).unwrap();
    let connection = Uuid::now_v7();
    let reason = "Prepare explicit authentication storage test authority".to_owned();
    assert!(matches!(
        write::<platform::SetDraft>(
            cells,
            platform::Change {
                actor,
                connection,
                expected_version: 0,
                name: "Initial test connection".into(),
                client: client.clone(),
                reason: reason.clone()
            }
        )
        .await,
        platform::Outcome::Applied(_)
    ));
    let test = Uuid::now_v7();
    // These are modeled trusted-driver facts for storage tests. Provider
    // protocol qualification belongs to the real HTTP driver tests.
    let evidence = TestEvidence {
        client: client.clone(),
        callback: format!("https://git.example/auth/connections/{connection}/callback"),
        secret_version: None,
        endpoints: EffectiveEndpoints::Oidc {
            authorization_url: issuer.join("authorize").unwrap().to_string(),
            token_url: issuer.join("token").unwrap().to_string(),
            jwks_url: issuer.join("keys").unwrap().to_string(),
        },
        capabilities: ProtocolCapabilities::Oidc {
            token_auth: crate::auth::connections::OidcTokenAuth::None,
            groups_scope: true,
            can_sign_up: false,
            authorization_response_iss_parameter_supported: false,
        },
        network_evidence: [7; 32],
    };
    let lifecycle::Outcome::Applied(tested) = write::<lifecycle::RecordTest>(
        cells,
        lifecycle::RecordTestInput {
            actor,
            connection,
            expected_version: 0,
            expected_draft_version: 1,
            test,
            evidence,
            reason: reason.clone(),
        },
    )
    .await
    else {
        panic!("Native test evidence was not recorded")
    };
    assert!(matches!(
        write::<lifecycle::Activate>(
            cells,
            lifecycle::ActivateInput {
                actor,
                connection,
                expected_version: tested.version,
                test,
                reason: reason.clone()
            }
        )
        .await,
        lifecycle::Outcome::Applied(_)
    ));
    cells
        .query::<lifecycle::GetRuntime>(Address::Directory, None, connection)
        .await
        .unwrap()
        .output
        .unwrap()
}

impl Fixture {
    pub(crate) async fn new(store: Store) -> Self {
        let store = crate::tests::storage::bind_origin(store);
        let runtime = TestRuntime::start("127.0.0.1:8788".parse().unwrap()).await;
        runtime.client.initialize(Address::Directory).await.unwrap();
        let mut state_key = tempfile::NamedTempFile::new().unwrap();
        state_key.write_all(&[42; 32]).unwrap();
        let state_key = Arc::new(state_key);
        let config = OidcConfig {
            provider: AuthProvider::Oidc,
            issuer: openidconnect::IssuerUrl::new("https://id.example".into()).unwrap(),
            public_url: "https://git.example".parse().unwrap(),
            client_id: "crab".into(),
            client_secret_file: None,
            state_key_file: Some(state_key.path().to_owned()),
            scim_token_file: None,
            github: None,
        };
        let client = ClientConfig::Oidc {
            issuer: config.issuer.as_str().into(),
            client_id: config.client_id.clone(),
            client_secret_file: None,
        };
        // Original accounts precede the source fence. No read-time enrollment or
        // synthetic readiness marker can stand in for this native preparation.
        let accounts = write::<RegisterAccounts>(
            &runtime.client,
            vec![
                IdentityKey {
                    issuer: client.issuer().into(),
                    subject: "alice".into(),
                },
                IdentityKey {
                    issuer: client.issuer().into(),
                    subject: "bob".into(),
                },
            ],
        )
        .await;
        let snapshot = activate(&runtime.client, accounts[0], client.clone()).await;
        let connection = snapshot.connection;
        let reason = "Qualify the explicit original identity source".to_owned();
        let preparation::Outcome::Applied(progress) = write::<preparation::Prepare>(
            &runtime.client,
            preparation::Input {
                connection,
                connection_version: 1,
                client,
                actor: accounts[0],
                reason,
            },
        )
        .await
        else {
            panic!("Original identity preparation was not applied")
        };
        assert!(progress.complete);
        let source = IdentitySource::for_connection(&snapshot, &progress).unwrap();
        let mut bindings = Vec::new();
        for subject in ["alice", "bob"] {
            bindings.push(
                runtime
                    .client
                    .query::<identities::LookupIdentity>(
                        Address::Directory,
                        None,
                        identities::Identity {
                            connection,
                            identity: IdentityKey {
                                issuer: snapshot.evidence.client.issuer().into(),
                                subject: subject.into(),
                            },
                        },
                    )
                    .await
                    .unwrap()
                    .output
                    .unwrap(),
            );
        }
        let root = StorageRoot::memory(store, "root");
        let auth = Authentication::new(config.clone(), &root, runtime.client.clone())
            .await
            .unwrap();
        assert!(auth.refresh_accounts_prepared().await);
        let frame = serde_json::to_value(auth.original_source_status().await.unwrap()).unwrap();
        let qualification = serde_json::from_value(serde_json::json!({
            "expected_source":frame["source"],
            "expected_preparation_digest":frame["preparation_digest"],
            "connection":connection,
            "actor":accounts[0],
            "reason":"Qualify the authentication fixture physical namespace",
            "writers_drained":true,
        }))
        .unwrap();
        auth.qualify_original_source(qualification).await.unwrap();
        Self {
            auth,
            state_key,
            runtime,
            snapshot,
            source,
            alice: bindings.remove(0),
            bob: bindings.remove(0),
            root,
            config,
        }
    }
    pub(crate) async fn replica(&self) -> Authentication {
        let auth =
            Authentication::new(self.config.clone(), &self.root, self.runtime.client.clone())
                .await
                .unwrap();
        assert!(auth.refresh_accounts_prepared().await);
        auth
    }
    pub(crate) fn session(&self, subject: &str, key: [u8; 32]) -> Arc<Session> {
        let binding = match subject {
            "alice" => &self.alice,
            "bob" => &self.bob,
            _ => panic!("Use an explicitly prepared test identity"),
        };
        session_for(&self.snapshot, self.source.clone(), binding, key)
    }
    pub(crate) async fn independent(
        &self,
        issuer: &str,
        subject: &str,
    ) -> (RuntimeSnapshot, IdentitySource, identities::Binding) {
        let snapshot = activate(
            &self.runtime.client,
            self.alice.account,
            ClientConfig::Oidc {
                issuer: issuer.into(),
                client_id: "independent-client".into(),
                client_secret_file: None,
            },
        )
        .await;
        let identities::Outcome::Applied(binding) = write::<identities::OperatorSetBinding>(
            &self.runtime.client,
            identities::OperatorChange {
                actor: self.alice.account,
                connection_version: snapshot.draft_version,
                account: self.alice.account,
                identity: identities::Identity {
                    connection: snapshot.connection,
                    identity: IdentityKey {
                        issuer: snapshot.evidence.client.issuer().into(),
                        subject: subject.into(),
                    },
                },
                expected_version: 0,
                active: true,
                reason: "Model an explicit operator-approved account binding".into(),
            },
        )
        .await
        else {
            panic!("Independent identity binding failed")
        };
        let progress = self
            .runtime
            .client
            .query::<preparation::Status>(Address::Directory, None, ())
            .await
            .unwrap()
            .output
            .unwrap();
        let source = IdentitySource::for_connection(&snapshot, &progress).unwrap();
        (snapshot, source, binding)
    }
    pub(crate) async fn close(&self) {
        self.runtime.shutdown().await.unwrap();
    }
}

pub(crate) fn session_for(
    snapshot: &RuntimeSnapshot,
    source: IdentitySource,
    binding: &identities::Binding,
    key: [u8; 32],
) -> Arc<Session> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let context = SessionContext::new(
        snapshot,
        source,
        binding,
        AuthenticationEvidence {
            verified_at: now,
            auth_time: None,
            acr: None,
            amr: vec![],
        },
    )
    .unwrap();
    Arc::new(
        Session::new(
            context,
            binding.account,
            Identity {
                issuer: binding.identity.identity.issuer.clone(),
                subject: binding.identity.identity.subject.clone(),
                name: binding.identity.identity.subject.clone(),
            },
            vec![],
            now + 600,
            key,
        )
        .unwrap(),
    )
}
