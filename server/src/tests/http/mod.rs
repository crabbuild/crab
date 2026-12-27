pub(crate) mod browser;
pub(crate) mod organizations;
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
use serde_json::Value;
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};
use url::Url;
use uuid::Uuid;

mod provider;
pub(crate) use provider::{KEY_ONE, KEY_TWO, MetadataGate, Provider, start_provider};

pub(crate) const TEST_SCIM_TOKEN: &str = "crab-fixture-user-provisioning-token-only";

pub(crate) fn rustfs_bucket(fixture: &str) -> (Store, String) {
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
    (store, prefix)
}

pub(crate) fn rustfs_store(fixture: &str) -> Store {
    let (store, prefix) = rustfs_bucket(fixture);
    Store::new(Arc::new(object_store::prefix::PrefixStore::new(
        Arc::clone(store.inner()),
        prefix,
    )))
}

#[derive(Default)]
struct TestAuthFiles {
    billing_client: Option<Arc<crate::cells::CellClient>>,
    agent_executor: Option<crate::AgentExecutorConfig>,
    agent: Option<crate::AgentProfile>,
    executor: Option<Box<dyn FnOnce(Uuid, u32) -> crate::ActionsExecutorConfig + Send>>,
    query: Option<(
        Arc<crate::cells::CellClient>,
        crate::iceberg::scheduler::Fleet,
    )>,
    unprepared_directory: bool,
    state_key: Option<std::path::PathBuf>,
    scim_token: Option<std::path::PathBuf>,
    download_url: Option<Url>,
    billing: Option<crate::BillingConfig>,
    storage_root: Option<crate::storage_root::StorageRoot>,
}

type TestPipelines =
    Box<dyn FnOnce(Uuid) -> futures_util::future::BoxFuture<'static, crate::api::Pipelines> + Send>;

pub(crate) struct Harness {
    pub(crate) sql_work:
        Option<tokio::sync::mpsc::Receiver<crate::cells::repository::iceberg_wakes::Wake>>,
    pub(crate) source_work:
        Option<tokio::sync::mpsc::Receiver<crate::cells::repository::actions::push::Work>>,
    pub(crate) executor: Option<Arc<crate::cells::enrollment::Enrollment>>,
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
}

impl Harness {
    pub(crate) async fn with_billing(billing: crate::BillingConfig) -> Self {
        let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
        Self::with_billing_on_root(
            billing,
            crate::storage_root::StorageRoot::memory(store, "billing-fixture"),
        )
        .await
    }

    pub(crate) async fn with_billing_on_root(
        billing: crate::BillingConfig,
        root: crate::storage_root::StorageRoot,
    ) -> Self {
        Self::with_billing_client(billing, root, None).await
    }

    pub(crate) async fn with_billing_client(
        billing: crate::BillingConfig,
        root: crate::storage_root::StorageRoot,
        billing_client: Option<Arc<crate::cells::CellClient>>,
    ) -> Self {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), [42_u8; 32]).unwrap();
        let prefix = root.prefix.clone();
        let harness = Self::configured(
            false,
            false,
            root.store.clone(),
            &prefix,
            Some(TestAuthFiles {
                state_key: Some(file.path().to_owned()),
                billing: Some(billing),
                billing_client,
                storage_root: Some(root),
                ..Default::default()
            }),
            None,
            None,
            None,
        )
        .await;
        harness.prepare_account_credentials().await;
        harness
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
        let primary = self
            .server
            .repositories
            .get(&("team".into(), "private".into()))
            .unwrap();
        let placement = format!("test-{name}");
        let mut config = primary.config.clone();
        config.name = name.into();
        let root = config.prefix.strip_suffix("test").unwrap();
        config.prefix = format!("{root}{placement}");
        let layout = StoreLayout::with_global_prefix(
            primary.store.clone(),
            config.prefix.clone(),
            primary.layout.global_prefix().into(),
        );
        crab_write::capsule_protocol::initialize(&layout, &"1".repeat(64), "refs/heads/main")
            .await
            .unwrap();
        let catalog = self.server.catalog.as_ref().unwrap();
        let record = catalog
            .adopt_repository(
                config.owner.clone(),
                config.name.clone(),
                placement,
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

    // Lets every visitor read a repository without an organization.
    pub(crate) async fn publish(&self, id: Uuid) -> crate::catalog::CatalogDocument {
        use crate::catalog::{MembershipActor, visibility};
        let catalog = self.server.catalog().unwrap();
        let (document, _) = catalog.load_snapshot().await.unwrap();
        let public = visibility::Setting {
            version: 0,
            value: visibility::Visibility::Public,
        };
        let owner = MembershipActor {
            issuer: self.provider.issuer.clone(),
            subject: "alice-id".into(),
        };
        catalog
            .change_visibility(document.version, id, public, owner, 1)
            .await
            .unwrap()
    }

    pub(crate) async fn drain_account_audit(&self) {
        use crate::cells::{Address, directory::security_audit};
        let cells = self.server.cells().unwrap();
        cells.initialize(Address::Directory).await.unwrap();
        cells
            .command::<security_audit::Prepare>(
                Address::Directory,
                crate::app::mutation_identity().unwrap(),
                (),
            )
            .await
            .unwrap();
        let auth = self.server.auth.as_ref().unwrap();
        let mut acknowledged_in_sweep = 0;
        let mut observed_boundary = false;
        for _ in 0..100 {
            let progress = auth
                .reconcile_account_audit(cells.as_ref(), true)
                .await
                .unwrap();
            assert_eq!(progress.failed, 0);
            acknowledged_in_sweep += progress.acknowledged;
            if progress.sweep_complete {
                if observed_boundary && acknowledged_in_sweep == 0 {
                    return;
                }
                // An existing cursor may start mid-sweep. Only a whole
                // subsequently observed idle sweep proves this fixture drained.
                observed_boundary = true;
                acknowledged_in_sweep = 0;
            }
        }
        panic!("account security audit fixture did not drain");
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
        let issues_git_token = method == reqwest::Method::POST && path == "/api/git-token";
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
        let named = path.strip_prefix("/api/repos/team/");
        let named = named.and_then(|rest| rest.split('/').next());
        let repository = |name: &str| {
            let repositories = &self.server.repositories;
            repositories.get(&("team".into(), name.into()))
        };
        if let Some(repository) = named.and_then(repository).or_else(|| repository("private")) {
            request = request.header("x-crab-repository-id", repository.id.to_string());
        }
        let response = request.json(&body).send().await.unwrap();
        if issues_git_token && response.status().is_success() {
            // These router fixtures have no production audit reconciler. Tests
            // for credential backpressure send the raw requests themselves.
            self.drain_account_audit().await;
        }
        response
    }

    pub(crate) async fn local() -> Self {
        let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
        let harness = Self::configured(false, false, store, "", None, None, None, None).await;
        harness.initialize_directory().await;
        harness
    }

    pub(crate) async fn new(confidential: bool) -> Self {
        Self::new_with_auth(confidential, false).await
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
            Some(TestAuthFiles {
                state_key: Some(key.path().to_owned()),
                download_url: Some(viewer),
                ..Default::default()
            }),
            None,
            None,
            None,
        )
        .await;
        harness.initialize_directory().await;
        harness
    }

    pub(crate) async fn new_unprepared(confidential: bool) -> Self {
        let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
        Self::configured(
            confidential,
            false,
            store,
            "",
            Some(TestAuthFiles {
                unprepared_directory: true,
                ..Default::default()
            }),
            None,
            None,
            None,
        )
        .await
    }

    pub(crate) async fn new_github() -> Self {
        Self::new_with_auth(true, true).await
    }

    async fn new_with_auth(confidential: bool, github: bool) -> Self {
        let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
        Self::new_with_store(confidential, github, store).await
    }

    pub(crate) async fn with_agent(profile: crate::AgentProfile, store: Store) -> Self {
        Self::keyed(
            "agents",
            store,
            TestAuthFiles {
                agent: Some(profile),
                ..Default::default()
            },
        )
        .await
    }

    #[cfg(target_os = "linux")]
    pub(crate) async fn with_agent_executor(
        profile: crate::AgentProfile,
        config: crate::AgentExecutorConfig,
        store: Store,
    ) -> Self {
        Self::keyed(
            "agents",
            store,
            TestAuthFiles {
                agent: Some(profile),
                agent_executor: Some(config),
                ..Default::default()
            },
        )
        .await
    }

    #[cfg(target_os = "linux")]
    pub(crate) async fn with_agent_and_actions(
        profile: crate::AgentProfile,
        store: Store,
        configure: impl FnOnce(Uuid, u32) -> crate::ActionsExecutorConfig + Send + 'static,
    ) -> Self {
        Self::keyed(
            "agents",
            store,
            TestAuthFiles {
                agent: Some(profile),
                executor: Some(Box::new(configure)),
                ..Default::default()
            },
        )
        .await
    }

    pub(crate) async fn with_executor(
        store: Store,
        configure: impl FnOnce(Uuid, u32) -> crate::ActionsExecutorConfig + Send + 'static,
    ) -> Self {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), [42_u8; 32]).unwrap();
        Self::configured(
            false,
            false,
            store,
            // Receipts name the storage path. Without a prefix the catalog
            // would reopen the repository, for example after a transfer, at
            // another path than this fixture first gives it.
            "actions",
            Some(TestAuthFiles {
                executor: Some(Box::new(configure)),
                state_key: Some(file.path().to_owned()),
                ..Default::default()
            }),
            None,
            None,
            None,
        )
        .await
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
        Self::configured(
            confidential,
            github,
            store,
            catalog_prefix,
            Some(TestAuthFiles::default()),
            None,
            None,
            None,
        )
        .await
    }

    pub(crate) async fn with_pipelines<F, Fut>(configure: F) -> Self
    where
        F: FnOnce(Uuid) -> Fut + Send + 'static,
        Fut: Future<Output = crate::api::Pipelines> + Send + 'static,
    {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), [42_u8; 32]).unwrap();
        let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
        let harness = Self::configured(
            false,
            false,
            store,
            "pipelines",
            Some(TestAuthFiles {
                state_key: Some(file.path().to_owned()),
                ..Default::default()
            }),
            Some(Box::new(move |repository| Box::pin(configure(repository)))),
            None,
            None,
        )
        .await;
        harness.initialize_directory().await;
        harness
    }

    pub(crate) async fn with_ci_key(catalog_prefix: &str) -> Self {
        Self::with_ci_key_store(
            catalog_prefix,
            Store::new(Arc::new(object_store::memory::InMemory::new())),
        )
        .await
    }

    pub(crate) async fn with_ci_key_store(catalog_prefix: &str, store: Store) -> Self {
        Self::keyed(catalog_prefix, store, TestAuthFiles::default()).await
    }

    #[cfg(unix)]
    pub(crate) fn replica_auth(&self) -> Authentication {
        self.replica_auth_at(&self.origin, self.server.catalog.as_ref().unwrap().root())
    }

    /// The accounts of this harness for a server at `origin` that reads them from `root`.
    #[cfg(unix)]
    pub(crate) fn replica_auth_at(
        &self,
        origin: &str,
        root: &crate::storage_root::StorageRoot,
    ) -> Authentication {
        Self::replica_identity(&self.provider.issuer, origin, root)
    }

    #[cfg(unix)]
    pub(crate) fn replica_identity(
        issuer: &str,
        origin: &str,
        root: &crate::storage_root::StorageRoot,
    ) -> Authentication {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), [42_u8; 32]).unwrap();
        let config = crate::OidcConfig {
            provider: crate::AuthProvider::Oidc,
            issuer: openidconnect::IssuerUrl::new(issuer.to_owned()).unwrap(),
            public_url: Url::parse(origin).unwrap(),
            client_id: "crab-browser".into(),
            client_secret_file: None,
            state_key_file: Some(file.path().to_owned()),
            scim_token_file: None,
            github: None,
        };
        Authentication::new(config, root).unwrap()
    }

    pub(crate) async fn with_query_fleet(
        client: Arc<crate::cells::CellClient>,
        fleet: crate::iceberg::scheduler::Fleet,
        store: Store,
        agent: Option<crate::AgentProfile>,
    ) -> Self {
        // All hosts share the same resolved fixture transport.
        let store = store.with_target_identity(*blake3::hash(Uuid::now_v7().as_bytes()).as_bytes());
        Self::keyed(
            "query-fleet",
            store,
            TestAuthFiles {
                query: Some((client, fleet)),
                agent,
                ..Default::default()
            },
        )
        .await
    }

    async fn keyed(catalog_prefix: &str, store: Store, options: TestAuthFiles) -> Self {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), [42_u8; 32]).unwrap();
        let harness = Self::configured(
            false,
            false,
            store,
            catalog_prefix,
            Some(TestAuthFiles {
                state_key: Some(file.path().to_owned()),
                ..options
            }),
            None,
            None,
            None,
        )
        .await;
        harness.initialize_directory().await;
        harness.prepare_account_credentials().await;
        harness
    }

    async fn prepare_account_credentials(&self) {
        for frame in 0..100 {
            let state = serde_json::to_value(
                self.server
                    .auth
                    .as_ref()
                    .unwrap()
                    .prepare_credentials()
                    .await
                    .unwrap(),
            )
            .unwrap();
            if state["state"] == "ready" {
                break;
            }
            assert!(
                frame < 99,
                "credential source fixture preparation did not finish"
            );
        }
    }

    pub(crate) async fn with_notification_email(github: bool, endpoint: Url) -> Self {
        let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
        let harness = Self::configured(
            github,
            github,
            store,
            "",
            Some(TestAuthFiles::default()),
            None,
            Some(endpoint),
            None,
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
            Some(TestAuthFiles {
                state_key: Some(file.path().to_owned()),
                ..Default::default()
            }),
            None,
            None,
            Some((endpoints.into_iter().collect(), repository)),
        )
        .await;
        harness.initialize_directory().await;
        harness
    }

    pub(crate) async fn scim() -> Self {
        Self::scim_with_store(Store::new(Arc::new(object_store::memory::InMemory::new()))).await
    }

    pub(crate) async fn scim_with_store(store: Store) -> Self {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), format!("{TEST_SCIM_TOKEN}\n")).unwrap();
        let harness = Self::configured(
            false,
            false,
            store,
            "",
            Some(TestAuthFiles {
                scim_token: Some(file.path().to_owned()),
                ..Default::default()
            }),
            None,
            None,
            None,
        )
        .await;
        harness.initialize_directory().await;
        harness
    }

    async fn configured(
        confidential: bool,
        github: bool,
        store: Store,
        catalog_prefix: &str,
        auth_files: Option<TestAuthFiles>,
        pipelines: Option<TestPipelines>,
        email_endpoint: Option<Url>,
        webhook_endpoints: Option<(Vec<Url>, Option<Uuid>)>,
    ) -> Self {
        let (provider, provider_task) = start_provider(0).await;
        provider.confidential.store(confidential, Ordering::SeqCst);
        let secret_file = confidential.then(|| {
            let file = tempfile::NamedTempFile::new().unwrap();
            std::fs::write(file.path(), "fixture-only-secret\r\n").unwrap();
            file
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let origin = format!("http://{address}");
        let mut auth_files = auth_files;
        let agent = auth_files.as_mut().and_then(|files| files.agent.take());
        let configure = auth_files.as_mut().and_then(|files| files.executor.take());
        let billing_client = auth_files
            .as_mut()
            .and_then(|files| files.billing_client.take());
        let agent_executor = auth_files.as_mut().and_then(|f| f.agent_executor.take());
        let query = auth_files.as_mut().and_then(|files| files.query.take());
        let root = auth_files
            .as_mut()
            .and_then(|files| files.storage_root.take())
            .unwrap_or_else(|| {
                crate::storage_root::StorageRoot::memory(store.clone(), catalog_prefix)
            });
        // A shared state key is what S3 access needs; tests serve S3 themselves.
        let s3 = auth_files
            .as_ref()
            .is_some_and(|files| files.state_key.is_some())
            .then(|| crate::S3Config {
                listen: std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
                url: None,
            });
        let download_url = auth_files
            .as_ref()
            .and_then(|files| files.download_url.clone());
        let unprepared_directory = auth_files
            .as_ref()
            .is_some_and(|files| files.unprepared_directory);
        let billing_config = auth_files.as_ref().and_then(|files| files.billing.clone());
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
            Some(Authentication::new(auth_config, &root).unwrap())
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
            required_workflows: Vec::new(),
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
                members: vec![
                    crate::RepositoryMember {
                        subject: "alice-id".into(),
                        name: "Alice".into(),
                        access: crate::RepositoryAccess::Admin,
                    },
                    crate::RepositoryMember {
                        subject: "bob-id".into(),
                        name: "Bob".into(),
                        access: crate::RepositoryAccess::Read,
                    },
                ],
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
        let agent = agent.map(|mut profile| {
            profile.repository = repository.id;
            profile.owner_epoch = repository.ownership_epoch;
            crate::api::agents::validate(std::slice::from_ref(&profile)).unwrap();
            profile
        });
        let mut runtime = None;
        let mut sql_work = None;
        let mut source_work = None;
        let mut executor = None;
        let mut agent_host = None;
        let external = query
            .as_ref()
            .map(|(client, _)| client.clone())
            .or(billing_client);
        let client = match external {
            Some(client) => client,
            None => {
                let (cells, work, sql) =
                    crate::cells::runtime::TestRuntime::start_with_source_work(
                        address,
                        configure.map(|f| f(repository.id, repository.ownership_epoch)),
                        agent_executor.zip(agent.clone()),
                    )
                    .await;
                executor = cells.executor.clone();
                agent_host = cells.agent_host.clone();
                source_work = Some(work);
                sql_work = Some(sql);
                let client = cells.client.clone();
                runtime = Some(cells as Arc<dyn crate::cells::runtime::TestShutdown>);
                client
            }
        };
        let billing = match billing_config {
            Some(mut config) => {
                config.public_url = Url::parse(&origin).unwrap();
                Some(Arc::new(
                    crate::billing::Billing::open(&config, client.clone())
                        .await
                        .unwrap(),
                ))
            }
            None => None,
        };
        client
            .repository(repository.id)
            .unwrap()
            .client
            .initialize(repository.id)
            .await
            .unwrap();
        // Match the deployed catalog boundary before exposing the ready repository.
        catalog.mark_cell_ready(repository.id).await.unwrap();
        let approvals = executor.as_ref().map(|host| host.approvals.subscribe());
        let owner = client.repository_owner(repository.id).await.unwrap().node;
        if let Some(auth) = &auth {
            use crate::cells::{Address, directory::security_audit};
            if !unprepared_directory {
                client.initialize(Address::Directory).await.unwrap();
                client
                    .command::<security_audit::Prepare>(
                        Address::Directory,
                        crate::app::mutation_identity().unwrap(),
                        (),
                    )
                    .await
                    .unwrap();
            }
            for frame in 0..100 {
                if serde_json::to_value(auth.prepare_account_audit().await.unwrap()).unwrap()["state"]
                    == "ready"
                {
                    break;
                }
                assert!(
                    frame < 99,
                    "fresh authentication preparation did not finish"
                );
            }
        }
        let server = Arc::new({
            let mut server = Server::for_test(
                BTreeMap::from([(("team".into(), "private".into()), repository)]).into(),
                admission_store,
                4,
            );
            server.download_url = download_url;
            server.cells = Some(client.clone());
            server.cell_test_runtime = runtime;
            if let Some((_, fleet)) = query {
                server.query_memory(4 << 30);
                server.iceberg.fleet = Some(fleet);
            }
            server.cursor_key = [7; 32];
            let webhook_key = auth.as_ref().and_then(|auth| auth.webhook_key().copied());
            server.auth = auth;
            server.agent_profiles = crate::api::agents::checked_profiles(agent.as_slice()).await;
            server.s3 = s3;
            server.billing = billing;
            if let Some(approvals) = approvals {
                server.actions_approvals = approvals;
            }
            // Take the same owner admission and publication fence as a managed
            // write in a deployed server.
            server.route_test_repository_owners(owner);
            if let Some(configure) = pipelines {
                server.pipelines = configure(record.id).await;
            }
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
        if let Some(executor) = &executor {
            assert!(executor.server.set(Arc::downgrade(&server)).is_ok());
        }
        if let Some(host) = agent_host {
            assert!(host.server.set(Arc::downgrade(&server)).is_ok());
        }
        crate::api::agents::listen(&server);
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
        Self {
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
            source_work,
            sql_work,
            executor,
            tasks: vec![task, provider_task],
        }
    }

    pub(crate) async fn start_login(&self) -> (String, String) {
        let response = self
            .http
            .get(format!(
                "{}/auth/login?return_to=%2Fteam%2Fprivate",
                self.origin
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        let cookie = cookie_pair(&response, "crab_login");
        let response = self
            .http
            .get(response.headers()[header::LOCATION].to_str().unwrap())
            .send()
            .await
            .unwrap();
        (
            response.headers()[header::LOCATION]
                .to_str()
                .unwrap()
                .to_owned(),
            cookie,
        )
    }

    pub(crate) async fn login(&self) -> String {
        let session = self.login_with_pending_account_audit().await;
        self.drain_account_audit().await;
        session
    }

    pub(crate) async fn login_with_pending_account_audit(&self) -> String {
        let (callback, cookie) = self.start_login().await;
        let response = self
            .http
            .get(callback)
            .header(header::COOKIE, cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(response.headers()[header::LOCATION], "/team/private");
        let full = response
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .find(|value| value.to_str().unwrap().starts_with("crab_session="))
            .unwrap()
            .to_str()
            .unwrap();
        assert!(full.contains("HttpOnly; SameSite=Lax"));
        cookie_pair(&response, "crab_session")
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
