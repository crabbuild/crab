pub(crate) mod browser;
pub(crate) mod credential_authority;
pub(crate) mod management;
pub(crate) mod organizations;
pub(crate) mod search;
use crate::{
    RepositoryConfig,
    auth::Authentication,
    catalog::CatalogStore,
    repository::Repository,
    server::{Server, http::router},
};
use axum::http::{StatusCode, header};
use crab_remote_git::RepositoryIdentity;
use crab_storage::{Store, StoreLayout};
use hmac::{Hmac, Mac};
use serde_json::Value;
use sha2::Sha256;
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};
use url::Url;
use uuid::Uuid;

mod auth;
pub(crate) use auth::distinct_application;
mod connections;
mod provider;
pub(crate) mod tenant_credentials;
pub(crate) mod tenant_sso;
pub(crate) use provider::{KEY_ONE, KEY_TWO, Provider, start_provider};

pub(crate) const TEST_SCIM_TOKEN: &str = "crab-fixture-user-provisioning-token-only";

pub(crate) fn rustfs_store(fixture: &str) -> Store {
    let required = |name| std::env::var(name).unwrap_or_else(|_| panic!("missing {name}"));
    let endpoint = required("CRAB_HTTP_CELL_TEST_ENDPOINT");
    assert_eq!(Url::parse(&endpoint).unwrap().host_str(), Some("127.0.0.1"));
    let store = crab_storage::build_explicit_store(
        &required("CRAB_HTTP_CELL_TEST_BUCKET"),
        crab_storage::ObjectStoreCredentials::Aws {
            access_key_id: required("AWS_ACCESS_KEY_ID"),
            secret_access_key: required("AWS_SECRET_ACCESS_KEY"),
            session_token: None,
            region: "us-east-1".into(),
        },
        Some(&endpoint),
        true,
    )
    .unwrap();
    let prefix = format!(
        "{}/{fixture}-{}",
        required("CRAB_HTTP_CELL_TEST_PREFIX"),
        Uuid::now_v7()
    );
    Store::new(Arc::new(object_store::prefix::PrefixStore::new(
        Arc::clone(store.inner()),
        prefix,
    )))
}

#[derive(Default)]
struct TestAuthFiles {
    state_key: Option<std::path::PathBuf>,
    scim_token: Option<std::path::PathBuf>,
    download_url: Option<Url>,
}

type TestGitHubActions = Box<dyn FnOnce(Uuid) -> crate::api::GitHubActions + Send>;

struct TestOptions<'a> {
    auth_files: Option<TestAuthFiles>,
    github_actions: Option<TestGitHubActions>,
    email_endpoint: Option<Url>,
    webhook_endpoints: Option<(Vec<Url>, Option<Uuid>)>,
    directory_prepared: bool,
    retained_accounts: &'a [&'a str],
    native_client: Option<Arc<crate::cells::CellClient>>,
}

impl Default for TestOptions<'_> {
    fn default() -> Self {
        Self {
            auth_files: Some(TestAuthFiles::default()),
            github_actions: None,
            email_endpoint: None,
            webhook_endpoints: None,
            directory_prepared: true,
            retained_accounts: &[],
            native_client: None,
        }
    }
}

pub(crate) struct Harness {
    pub(crate) origin: String,
    pub(crate) http: reqwest::Client,
    pub(crate) provider: Arc<Provider>,
    pub(crate) server: Arc<Server>,
    pub(crate) drop_next_git_push_reply: Arc<AtomicBool>,
    pub(crate) drop_next_import_reply: Arc<AtomicBool>,
    pub(crate) drop_next_fork_sync_reply: Arc<AtomicBool>,
    pub(crate) drop_next_merge_reply: Arc<AtomicBool>,
    pub(crate) drop_next_branch_update_reply: Arc<AtomicBool>,
    pub(crate) drop_next_suggestion_reply: Arc<AtomicBool>,
    // HEAD and GET arrivals at the logical-file origin, before cache delivery.
    pub(crate) download_requests: Arc<[AtomicU64; 2]>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
    auth_files: Vec<tempfile::NamedTempFile>,
    initial_connection_id: Option<Uuid>,
    bootstrap_operator: Option<Uuid>,
}

pub(crate) async fn github_workflow_delivery(
    h: &Harness,
    url: &str,
    secret: &str,
    delivery: Uuid,
    signed: &Value,
    body: &Value,
) -> StatusCode {
    github_workflow_request(&h.http, url, secret, delivery, signed, body)
        .send()
        .await
        .unwrap()
        .status()
}

pub(crate) fn github_workflow_request(
    client: &reqwest::Client,
    url: &str,
    secret: &str,
    delivery: Uuid,
    signed: &Value,
    body: &Value,
) -> reqwest::RequestBuilder {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(&serde_json::to_vec(signed).unwrap());
    let signature = blake3::Hash::from_bytes(mac.finalize().into_bytes().into());
    client
        .post(url)
        .header("x-github-event", "workflow_run")
        .header("x-github-delivery", delivery.to_string())
        .header("x-hub-signature-256", format!("sha256={signature}"))
        .json(body)
}

impl Harness {
    pub(crate) async fn repository_actor(
        &self,
        subject: &str,
        name: &str,
    ) -> crate::cells::repository::RepositoryActor {
        crate::cells::repository::RepositoryActor {
            authority: crate::auth::ActorAuthority::Account {
                account: self.account_id(subject).await,
            },
            attribution: crate::cells::repository::RepositoryAuthor {
                issuer: self.provider.issuer.clone(),
                subject: subject.into(),
                name: name.into(),
            },
        }
    }

    pub(crate) async fn account_id(&self, subject: &str) -> Uuid {
        use crate::cells::{
            Address,
            directory::{IdentityKey, identities},
        };
        let connection = self
            .initial_connection_id
            .expect("fixture requires a prepared original connection");
        let identity = identities::Identity {
            connection,
            identity: IdentityKey {
                issuer: self
                    .server
                    .auth
                    .as_ref()
                    .unwrap()
                    .original_client()
                    .issuer()
                    .into(),
                subject: subject.into(),
            },
        };
        self.server
            .cells()
            .unwrap()
            .query::<identities::LookupIdentity>(Address::Directory, None, identity)
            .await
            .unwrap()
            .output
            .expect("fixture identity must be explicitly enrolled before assigning a grant")
            .account
    }

    // Explicit retained-source tests inspect origins; serving fixture lookups
    // must use the qualified fixed binding, including accounts with no origin.
    pub(crate) async fn retained_account_id(&self, subject: &str) -> Uuid {
        use crate::cells::{
            Address,
            directory::{IdentityKey, LookupAccounts},
        };
        let accounts = self
            .server
            .cells()
            .unwrap()
            .query::<LookupAccounts>(
                Address::Directory,
                None,
                vec![IdentityKey {
                    issuer: self
                        .server
                        .auth
                        .as_ref()
                        .unwrap()
                        .original_client()
                        .issuer()
                        .into(),
                    subject: subject.into(),
                }],
            )
            .await
            .unwrap()
            .output;
        match accounts.as_slice() {
            [Some(account)] => *account,
            _ => panic!("retained fixture origin must be explicitly seeded before preparation"),
        }
    }

    /// Changes tested participants without making either the required administrator.
    pub(crate) async fn set_participant_access(
        &self,
        participants: &[Uuid],
        access: crate::RepositoryAccess,
    ) {
        // Verify a separate account through the real login path. The tested
        // author and collision account must stay Read/Write, not gain Admin.
        let previous = {
            let mut claims = self.provider.claims.lock().await;
            let previous = claims.clone();
            claims.insert(
                "sub".into(),
                serde_json::json!("fixture-roster-administrator"),
            );
            claims.insert(
                "preferred_username".into(),
                serde_json::json!("Fixture administrator"),
            );
            claims.insert("groups".into(), serde_json::json!([]));
            previous
        };
        let cookie = self.login().await;
        *self.provider.claims.lock().await = previous;
        let session = self.json("/api/session", &cookie).await;
        let administrator: Uuid = serde_json::from_value(session["account"].clone()).unwrap();
        assert!(!participants.contains(&administrator));
        let catalog = self.server.catalog().unwrap();
        // A later Read→Write setup must preserve this administrator rather
        // than replacing the roster from the routing config's older snapshot.
        let mut members = catalog.membership("team", "private").await.unwrap().members;
        assert!(
            participants
                .iter()
                .all(|id| members.iter().any(|member| member.account == *id))
        );
        for member in &mut members {
            if participants.contains(&member.account) {
                member.access = access;
            }
        }
        if !members.iter().any(|member| member.account == administrator) {
            members.push(crate::RepositoryMember {
                account: administrator,
                name: "Fixture administrator".into(),
                access: crate::RepositoryAccess::Admin,
            });
        }
        catalog
            .set_members("team", "private", members, true)
            .await
            .unwrap();
    }

    pub(crate) async fn deliver_notifications(&self, owner: &str, name: &str) {
        let repo = self
            .server
            .repositories
            .get(&(owner.into(), name.into()))
            .unwrap();
        crate::server::mentions::drain_repository(&self.server, &repo)
            .await
            .unwrap();
    }

    pub(crate) async fn add_repository(&self, name: &str) {
        self.add_repository_in_namespace("team", name).await;
    }

    pub(crate) async fn add_repository_in_namespace(&self, owner: &str, name: &str) {
        let primary = self
            .server
            .repositories
            .get(&("team".into(), "private".into()))
            .unwrap();
        let mut config = primary.config.clone();
        config.owner = owner.into();
        config.name = name.into();
        config.prefix = format!("test-{name}");
        let layout = StoreLayout::new(primary.store.clone(), config.prefix.clone());
        crab_write::capsule_protocol::initialize(&layout, &"1".repeat(64), "refs/heads/main")
            .await
            .unwrap();
        let catalog = self.server.catalog.as_ref().unwrap();
        let record = catalog
            .adopt_repository(
                config.owner.clone(),
                config.name.clone(),
                config.prefix.clone(),
                config.description.clone(),
                config.members.clone(),
            )
            .await
            .unwrap();
        self.server
            .cells()
            .unwrap()
            .repository(record.id)
            .unwrap()
            .client
            .initialize(record.id)
            .await
            .unwrap();
        super::storage::prepare_empty_locks(layout.store(), layout.repo_prefix()).await;
        super::storage::prepare_empty_publications(layout.store(), &layout, record.id).await;
        catalog.mark_cell_ready(primary.id).await.unwrap();
        catalog.mark_cell_ready(record.id).await.unwrap();
        let repository = Repository::new(
            record.id,
            config.clone(),
            layout,
            RepositoryIdentity::new("test", config.prefix.as_str(), 1).unwrap(),
        );
        let mut repositories: BTreeMap<_, _> = self
            .server
            .repositories
            .values()
            .into_iter()
            .map(|repository| {
                (
                    (
                        repository.config.owner.clone(),
                        repository.config.name.clone(),
                    ),
                    repository,
                )
            })
            .collect();
        repositories.insert((config.owner, config.name), Arc::new(repository));
        let (document, _) = catalog.load().await.unwrap();
        self.server
            .repositories
            .replace(crate::repository::catalog::RepositoryIndex::new(
                document.version,
                repositories,
            ));
    }

    pub(crate) async fn initialize_directory(&self) {
        self.server
            .cells()
            .unwrap()
            .initialize(crate::cells::Address::Directory)
            .await
            .unwrap();
    }

    /// Creates the profile whose username names the session's personal namespace.
    pub(crate) async fn choose_username(&self, cookie: &str, handle: &str) {
        self.write(
            reqwest::Method::POST,
            "/api/profile",
            cookie,
            serde_json::json!({"request_id":Uuid::now_v7(),"handle":handle,"name":handle}),
        )
        .await
        .error_for_status()
        .unwrap();
    }

    pub(crate) async fn assignee_id(&self, cookie: &str, name: &str) -> Value {
        let catalog = self.json("/api/repos/team/private/assignees", cookie).await;
        catalog["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["name"] == name)
            .unwrap()["id"]
            .clone()
    }

    pub(crate) async fn write(
        &self,
        method: reqwest::Method,
        path: &str,
        cookie: &str,
        body: Value,
    ) -> reqwest::Response {
        let session = self.json("/api/session", cookie).await;
        let mut request = self
            .http
            .request(method, format!("{}{path}", self.origin))
            .header(header::ORIGIN, &self.origin);
        if !cookie.is_empty() {
            request = request.header(header::COOKIE, cookie);
        }
        if let Some(csrf) = session["csrf"].as_str() {
            request = request.header("x-csrf-token", csrf);
        }
        if let Some(repository) = self
            .server
            .repositories
            .get(&("team".into(), "private".into()))
        {
            request = request.header("x-crab-repository-id", repository.id.to_string());
        }
        request.json(&body).send().await.unwrap()
    }

    pub(crate) async fn local() -> Self {
        let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
        let harness = Self::configured(
            false,
            false,
            store,
            "",
            TestOptions {
                auth_files: None,
                ..TestOptions::default()
            },
        )
        .await;
        harness.initialize_directory().await;
        harness
    }

    pub(crate) async fn new(confidential: bool) -> Self {
        Self::new_with_auth(confidential, false).await
    }

    /// Runs the full fixture qualification against a caller-owned native Host.
    pub(crate) async fn with_native_cells(
        store: Store,
        catalog_prefix: &str,
        client: Arc<crate::cells::CellClient>,
        retained_accounts: &[&str],
    ) -> Self {
        Self::configured(
            false,
            false,
            store,
            catalog_prefix,
            TestOptions {
                retained_accounts,
                native_client: Some(client),
                ..TestOptions::default()
            },
        )
        .await
    }

    pub(crate) async fn with_retained_accounts(confidential: bool, subjects: &[&str]) -> Self {
        Self::configured(
            confidential,
            false,
            Store::new(Arc::new(object_store::memory::InMemory::new())),
            "",
            TestOptions {
                retained_accounts: subjects,
                ..TestOptions::default()
            },
        )
        .await
    }

    pub(crate) async fn new_unprepared(confidential: bool, github: bool) -> Self {
        Self::configured(
            confidential,
            github,
            Store::new(Arc::new(object_store::memory::InMemory::new())),
            "",
            TestOptions {
                directory_prepared: false,
                ..TestOptions::default()
            },
        )
        .await
    }

    pub(crate) async fn with_downloads(viewer: Url) -> Self {
        let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
        Self::with_download_store(viewer, store).await
    }

    pub(crate) async fn with_download_store(viewer: Url, store: Store) -> Self {
        let key = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(key.path(), [42_u8; 32]).unwrap();
        let harness = Self::configured(
            false,
            false,
            store,
            "",
            TestOptions {
                auth_files: Some(TestAuthFiles {
                    state_key: Some(key.path().to_owned()),
                    download_url: Some(viewer),
                    ..Default::default()
                }),
                ..TestOptions::default()
            },
        )
        .await;
        harness.initialize_directory().await;
        harness
    }

    pub(crate) async fn new_github() -> Self {
        Self::new_with_auth(true, true).await
    }

    async fn new_with_auth(confidential: bool, github: bool) -> Self {
        let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
        Self::new_with_store(confidential, github, store).await
    }

    pub(crate) async fn new_with_store(confidential: bool, github: bool, store: Store) -> Self {
        Self::new_with_store_and_prefix(confidential, github, store, "").await
    }

    pub(crate) async fn new_with_store_and_prefix(
        confidential: bool,
        github: bool,
        store: Store,
        catalog_prefix: &str,
    ) -> Self {
        let harness = Self::configured(
            confidential,
            github,
            store,
            catalog_prefix,
            TestOptions::default(),
        )
        .await;
        harness.initialize_directory().await;
        harness
    }

    pub(crate) async fn with_ci_key(catalog_prefix: &str) -> Self {
        Self::with_ci_dispatch(catalog_prefix, None).await
    }

    pub(crate) async fn with_ci_dispatch(
        catalog_prefix: &str,
        github_actions: Option<TestGitHubActions>,
    ) -> Self {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), [42_u8; 32]).unwrap();
        let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
        let mut harness = Self::configured(
            false,
            false,
            store,
            catalog_prefix,
            TestOptions {
                auth_files: Some(TestAuthFiles {
                    state_key: Some(file.path().to_owned()),
                    ..Default::default()
                }),
                github_actions,
                ..TestOptions::default()
            },
        )
        .await;
        harness.auth_files.push(file);
        harness.initialize_directory().await;
        harness
    }

    pub(crate) async fn with_notification_email(github: bool, endpoint: Url) -> Self {
        let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
        let harness = Self::configured(
            github,
            github,
            store,
            "",
            TestOptions {
                email_endpoint: Some(endpoint),
                ..TestOptions::default()
            },
        )
        .await;
        harness.initialize_directory().await;
        harness
    }

    pub(crate) async fn with_scim_notification_email(endpoint: Url) -> Self {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), format!("{TEST_SCIM_TOKEN}\n")).unwrap();
        let harness = Self::configured(
            false,
            false,
            Store::new(Arc::new(object_store::memory::InMemory::new())),
            "",
            TestOptions {
                auth_files: Some(TestAuthFiles {
                    scim_token: Some(file.path().to_owned()),
                    ..Default::default()
                }),
                email_endpoint: Some(endpoint),
                ..TestOptions::default()
            },
        )
        .await;
        harness.initialize_directory().await;
        harness
    }

    pub(crate) async fn with_webhook_receivers(
        endpoints: impl IntoIterator<Item = Url>,
        repository: Option<Uuid>,
    ) -> Self {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), [42_u8; 32]).unwrap();
        let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
        let catalog_prefix = if repository.is_some() {
            "webhook-fork"
        } else {
            ""
        };
        let harness = Self::configured(
            false,
            false,
            store,
            catalog_prefix,
            TestOptions {
                auth_files: Some(TestAuthFiles {
                    state_key: Some(file.path().to_owned()),
                    ..Default::default()
                }),
                webhook_endpoints: Some((endpoints.into_iter().collect(), repository)),
                ..TestOptions::default()
            },
        )
        .await;
        harness.initialize_directory().await;
        harness
    }

    pub(crate) async fn scim() -> Self {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), format!("{TEST_SCIM_TOKEN}\n")).unwrap();
        let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
        let mut harness = Self::configured(
            false,
            false,
            store,
            "",
            TestOptions {
                auth_files: Some(TestAuthFiles {
                    scim_token: Some(file.path().to_owned()),
                    ..Default::default()
                }),
                ..TestOptions::default()
            },
        )
        .await;
        harness.auth_files.push(file);
        harness.initialize_directory().await;
        harness
    }

    async fn configured(
        confidential: bool,
        github: bool,
        store: Store,
        catalog_prefix: &str,
        options: TestOptions<'_>,
    ) -> Self {
        let TestOptions {
            auth_files,
            github_actions,
            email_endpoint,
            webhook_endpoints,
            directory_prepared,
            retained_accounts,
            native_client,
        } = options;
        let store = super::storage::bind_origin(store);
        // General authentication now needs a stable key; only the existing
        // explicitly keyed fixture requests the optional S3 listener.
        let s3_enabled = auth_files
            .as_ref()
            .is_some_and(|files| files.state_key.is_some());
        let mut auth_files = auth_files;
        let mut owned_auth_files = Vec::new();
        if let Some(files) = auth_files.as_mut()
            && files.state_key.is_none()
        {
            let file = tempfile::NamedTempFile::new().unwrap();
            std::fs::write(file.path(), [42_u8; 32]).unwrap();
            files.state_key = Some(file.path().to_owned());
            owned_auth_files.push(file);
        }
        let (provider, provider_task) = start_provider(0).await;
        provider.confidential.store(confidential, Ordering::SeqCst);
        let secret_file = confidential.then(|| {
            let file = tempfile::NamedTempFile::new().unwrap();
            std::fs::write(file.path(), "fixture-only-secret\r\n").unwrap();
            file
        });
        // OAuth material is reread at use, and replica constructors must read
        // the same configured key files for the entire fixture lifetime.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let origin = format!("http://{address}");
        // The injecting peer fixture owns the native Host. Only ordinary
        // harnesses allocate and shut down their own native runtime.
        let owned_cells = if native_client.is_none() {
            Some(crate::cells::runtime::TestRuntime::start(address).await)
        } else {
            None
        };
        let client = native_client.unwrap_or_else(|| owned_cells.as_ref().unwrap().client.clone());
        let members = if directory_prepared {
            use crate::cells::{
                Address,
                directory::{IdentityKey, RegisterAccounts},
            };
            client.initialize(Address::Directory).await.unwrap();
            let mut identities = vec![
                IdentityKey {
                    issuer: provider.issuer.clone(),
                    subject: if github { "4242" } else { "alice-id" }.into(),
                },
                IdentityKey {
                    issuer: provider.issuer.clone(),
                    subject: "bob-id".into(),
                },
            ];
            identities.extend(retained_accounts.iter().map(|subject| IdentityKey {
                issuer: provider.issuer.clone(),
                subject: (*subject).into(),
            }));
            if auth_files.is_none() {
                identities.push(crate::app::account(&crate::auth::Principal::local()).unwrap());
            }
            let accounts = client
                .command::<RegisterAccounts>(
                    Address::Directory,
                    crate::app::mutation_identity().unwrap(),
                    identities,
                )
                .await
                .unwrap()
                .output;
            vec![
                crate::RepositoryMember {
                    account: accounts[0],
                    name: "Alice".into(),
                    access: crate::RepositoryAccess::Admin,
                },
                crate::RepositoryMember {
                    account: accounts[1],
                    name: "Bob".into(),
                    access: crate::RepositoryAccess::Read,
                },
            ]
        } else {
            Vec::new()
        };
        let bootstrap_operator = members.first().map(|member| member.account);
        let root = crate::storage_root::StorageRoot::memory(store.clone(), catalog_prefix);
        // A shared state key is what S3 access needs; tests serve S3 themselves.
        let s3 = s3_enabled.then(|| crate::S3Config {
            listen: std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
            url: None,
        });
        let download_url = auth_files
            .as_ref()
            .and_then(|files| files.download_url.clone());
        let auth = if let Some(auth_files) = auth_files {
            let auth_config = if github {
                crate::OidcConfig {
                    provider: crate::AuthProvider::GitHub,
                    issuer: openidconnect::IssuerUrl::new(provider.issuer.clone()).unwrap(),
                    public_url: Url::parse(&origin).unwrap(),
                    client_id: "crab-browser".into(),
                    client_secret_file: secret_file.as_ref().map(|file| file.path().to_owned()),
                    state_key_file: auth_files.state_key,
                    scim_token_file: None,
                    github: Some(crate::GitHubConfig {
                        authorize_url: format!("{}/github/authorize", provider.issuer),
                        token_url: format!("{}/github/token", provider.issuer),
                        api_url: format!("{}/github/", provider.issuer),
                    }),
                }
            } else {
                crate::OidcConfig {
                    provider: crate::AuthProvider::Oidc,
                    issuer: openidconnect::IssuerUrl::new(provider.issuer.clone()).unwrap(),
                    public_url: Url::parse(&origin).unwrap(),
                    client_id: "crab-browser".into(),
                    client_secret_file: secret_file.as_ref().map(|file| file.path().to_owned()),
                    state_key_file: auth_files.state_key,
                    scim_token_file: auth_files.scim_token,
                    github: None,
                }
            };
            Some(
                Authentication::new(auth_config, &root, client.clone())
                    .await
                    .unwrap(),
            )
        } else {
            None
        };
        let protected_branches = vec![crate::BranchProtection {
            branch: "main".into(),
            required_approvals: 1,
            required_code_owner_reviews: false,
            require_last_push_approval: false,
            require_conversation_resolution: false,
            require_up_to_date: false,
            require_merge_queue: false,
            require_linear_history: false,
            allow_deletions: false,
            required_checks: vec!["ci/test".into()],
            required_integrations: vec![],
        }];
        let admission_store = store.clone();
        // Most fixtures place their seed repo at the bucket root. Exercise
        // catalog materialization and native Git with a deployed-style root.
        let layout = if catalog_prefix.is_empty() {
            StoreLayout::new(store, "test".into())
        } else {
            root.repository_layout(root.repository_prefix("test").unwrap())
        };
        let prefix = layout.repo_prefix().to_owned();
        let mut repository = Repository::new(
            uuid::Uuid::from_bytes([1; 16]),
            RepositoryConfig {
                groups: Vec::new(),
                owner: "team".into(),
                name: "private".into(),
                bucket: "test".into(),
                prefix: prefix.clone(),
                default_branch: "main".into(),
                description: "Private project".into(),
                members,
                protected_branches: protected_branches.clone(),
            },
            layout,
            RepositoryIdentity::new("test", prefix.as_str(), 1).unwrap(),
        );
        crab_write::capsule_protocol::initialize(
            &repository.layout,
            &"1".repeat(64),
            "refs/heads/main",
        )
        .await
        .unwrap();
        // Root initialization requires an empty repository prefix. Lock
        // certificates are repository data and must follow that ownership claim.
        super::storage::prepare_empty_locks(repository.layout.store(), &prefix).await;
        let catalog = CatalogStore::new(root);
        let record = catalog
            .adopt_repository(
                "team".into(),
                "private".into(),
                "test".into(),
                "Private project".into(),
                repository.config.members.clone(),
            )
            .await
            .unwrap();
        repository.id = record.id;
        client
            .repository(repository.id)
            .unwrap()
            .client
            .initialize(repository.id)
            .await
            .unwrap();
        super::storage::prepare_empty_publications(
            &repository.store,
            &repository.layout,
            repository.id,
        )
        .await;
        let server = Arc::new({
            let mut server = Server::for_test(
                BTreeMap::from([(("team".into(), "private".into()), repository)]).into(),
                crate::transfer_admission::TransferAdmission::new(
                    admission_store,
                    "test/.crab/http-server/v1/admission".into(),
                    4,
                ),
            );
            server.download_url = download_url;
            server.cells = Some(client.clone());
            server.cell_test_runtime =
                owned_cells.map(|runtime| runtime as Arc<dyn crate::cells::runtime::TestShutdown>);
            server.cursor_key = [7; 32];
            server.publication_preview_key = [8; 32];
            let webhook_key = auth.as_ref().and_then(|auth| auth.webhook_key().copied());
            server.auth = auth;
            server.s3 = s3;
            server.github_actions = github_actions.map(|configure| configure(record.id));
            server.webhook_sender = Some({
                let destinations: Vec<_> = webhook_endpoints
                    .into_iter()
                    .flat_map(|(urls, repository)| {
                        urls.into_iter().map(move |url| crate::WebhookDestination {
                            repository: repository.unwrap_or(record.id),
                            url,
                        })
                    })
                    .collect();
                crate::server::webhooks::Sender::new(&destinations, webhook_key, true).unwrap()
            });
            server.email = email_endpoint.map(|endpoint| {
                crate::server::email::Sender::with_endpoint(
                    "crab@example.test".into(),
                    "fixture-mail-key".into(),
                    &Url::parse(&origin).unwrap(),
                    endpoint,
                )
                .unwrap()
            });
            server.catalog = Some(catalog);
            server.git_import = Some(crate::git_import::ImportContext::for_test(address));
            server
        });
        let drop_next_git_push_reply = Arc::new(AtomicBool::new(false));
        let drop_next_import_reply = Arc::new(AtomicBool::new(false));
        let drop_next_fork_sync_reply = Arc::new(AtomicBool::new(false));
        let drop_next_merge_reply = Arc::new(AtomicBool::new(false));
        let drop_next_branch_update_reply = Arc::new(AtomicBool::new(false));
        let drop_next_suggestion_reply = Arc::new(AtomicBool::new(false));
        let download_requests = Arc::new([AtomicU64::new(0), AtomicU64::new(0)]);
        let app = router(Arc::clone(&server)).layer(axum::middleware::from_fn({
            let download_requests = Arc::clone(&download_requests);
            let drop_git_push = Arc::clone(&drop_next_git_push_reply);
            let drop_import = Arc::clone(&drop_next_import_reply);
            let drop_sync = Arc::clone(&drop_next_fork_sync_reply);
            let drop_merge = Arc::clone(&drop_next_merge_reply);
            let drop_branch_update = Arc::clone(&drop_next_branch_update_reply);
            let drop_suggestion = Arc::clone(&drop_next_suggestion_reply);
            move |request: axum::extract::Request, next: axum::middleware::Next| {
                if request.uri().path().starts_with("/downloads/") {
                    let index = usize::from(request.method() != axum::http::Method::HEAD);
                    download_requests[index].fetch_add(1, Ordering::SeqCst);
                }
                let drop_git_push = Arc::clone(&drop_git_push);
                let drop_import = Arc::clone(&drop_import);
                let drop_sync = Arc::clone(&drop_sync);
                let drop_merge = Arc::clone(&drop_merge);
                let drop_branch_update = Arc::clone(&drop_branch_update);
                let drop_suggestion = Arc::clone(&drop_suggestion);
                async move {
                    let is_git_push = request.method() == axum::http::Method::POST
                        && request.uri().path().ends_with("/git-receive-pack");
                    let is_import =
                        is_git_push && request.headers().contains_key("x-crab-internal-import");
                    let is_sync = request.method() == axum::http::Method::POST
                        && request.uri().path().ends_with("/fork-sync");
                    let is_merge = request.method() == axum::http::Method::POST
                        && request.uri().path().ends_with("/merge");
                    let is_branch_update = request.method() == axum::http::Method::POST
                        && request.uri().path().ends_with("/update-branch");
                    let is_suggestion = request.method() == axum::http::Method::POST
                        && request.uri().path().ends_with("/suggestions");
                    let mut response = next.run(request).await;
                    if response.status().is_success()
                        && (is_branch_update && drop_branch_update.swap(false, Ordering::SeqCst)
                            || is_merge && drop_merge.swap(false, Ordering::SeqCst)
                            || is_suggestion && drop_suggestion.swap(false, Ordering::SeqCst))
                    {
                        // Deliver the headers so Chromium cannot retry an
                        // interrupted connection before the app sees the loss.
                        response.headers_mut().remove(header::CONTENT_LENGTH);
                        *response.body_mut() = axum::body::Body::empty();
                    }
                    if response.status().is_success()
                        && (is_import && drop_import.swap(false, Ordering::SeqCst)
                            || is_git_push
                                && !is_import
                                && drop_git_push.swap(false, Ordering::SeqCst)
                            || is_sync && drop_sync.swap(false, Ordering::SeqCst))
                    {
                        response.headers_mut().remove(header::CONTENT_LENGTH);
                        *response.body_mut() =
                            axum::body::Body::from_stream(futures_util::stream::once(async {
                                Err::<bytes::Bytes, _>(std::io::Error::other(
                                    "test interrupted Git response",
                                ))
                            }));
                    }
                    response
                }
            }
        }));
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        owned_auth_files.extend(secret_file);
        let mut harness = Self {
            origin,
            http: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap(),
            provider,
            server,
            drop_next_git_push_reply,
            drop_next_import_reply,
            drop_next_fork_sync_reply,
            drop_next_merge_reply,
            drop_next_branch_update_reply,
            drop_next_suggestion_reply,
            download_requests,
            tasks: vec![task, provider_task],
            auth_files: owned_auth_files,
            initial_connection_id: None,
            bootstrap_operator,
        };
        if directory_prepared {
            if harness.server.auth.is_some() {
                harness.prepare_initial_connection().await;
            }
            let actor = harness.operator();
            super::storage::prepare_resources(&harness.server, actor).await;
            if let Some(connection) = harness.initial_connection_id {
                harness.test_and_activate_connection(connection).await;
            }
        }
        harness
    }

    pub(crate) async fn json(&self, path: &str, cookie: &str) -> Value {
        let mut request = self.http.get(format!("{}{path}", self.origin));
        if !cookie.is_empty() {
            request = request.header(header::COOKIE, cookie);
        }
        let response = request.send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        serde_json::from_slice(&response.bytes().await.unwrap()).unwrap()
    }

    pub(crate) async fn close(self) {
        self.server.cancellation.cancel();
        for task in self.tasks {
            task.abort();
            let _ = task.await;
        }
        self.server.finish_maintenance().await.unwrap();
        self.server.shutdown_runtimes().await.unwrap();
    }
}

pub(crate) fn cookie_pair(response: &reqwest::Response, name: &str) -> String {
    response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find(|value| value.starts_with(&format!("{name}=")))
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned()
}
