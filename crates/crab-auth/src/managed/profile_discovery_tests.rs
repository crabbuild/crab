use std::collections::VecDeque;
use std::sync::Mutex;

use super::*;
use crate::managed::{AuthFlow, CapabilityName, DiscoveryCache, OidcClientDiscovery, ServiceTrust};

struct MockTransport {
    responses: Mutex<VecDeque<Result<DiscoveryResponse>>>,
    requests: Mutex<Vec<DiscoveryRequest>>,
    reachable: bool,
}

#[async_trait]
impl DiscoveryTransport for MockTransport {
    async fn fetch(&self, request: DiscoveryRequest) -> Result<DiscoveryResponse> {
        self.requests.lock().unwrap().push(request);
        self.responses.lock().unwrap().pop_front().unwrap()
    }

    async fn probe_origin(
        &self,
        _endpoint: Url,
        _enterprise_ca: Option<PathBuf>,
        _system_roots: bool,
    ) -> bool {
        self.reachable
    }
}

fn document(authority: &str) -> DiscoveryDocument {
    DiscoveryDocument {
        schema_version: 1,
        authority: authority.to_owned(),
        api_base: format!("https://api.{authority}/v1"),
        api_versions: vec![1],
        oidc: OidcClientDiscovery {
            issuer: format!("https://identity.{authority}"),
            client_id: "crab-cli".to_owned(),
            scopes: vec!["openid".to_owned()],
        },
        auth_flows: vec![AuthFlow::new("authorization_code_pkce").unwrap()],
        service_version: "1.0.0".to_owned(),
        minimum_cli_version: "0.1.0".to_owned(),
        capabilities: vec![CapabilityName::new("gateway-v1").unwrap()],
        cache: DiscoveryCache {
            max_age_seconds: 60,
        },
    }
}

fn stored_profile(directory: &tempfile::TempDir, retrieved_at: u64) -> ServiceProfileStore {
    let store = ServiceProfileStore::new(directory.path().to_path_buf());
    let mut profile = ServiceProfile::new("crab.build", ServiceTrust::default()).unwrap();
    profile.discovery = Some(CachedDiscovery {
        document: document("crab.build"),
        retrieved_at_unix_seconds: retrieved_at,
        etag: Some("\"old\"".to_owned()),
    });
    store.store(&profile).unwrap();
    store
}

fn response(status: StatusCode, document: Option<&DiscoveryDocument>) -> DiscoveryResponse {
    DiscoveryResponse {
        status,
        etag: Some("\"new\"".to_owned()),
        cache_max_age_seconds: Some(60),
        body: document
            .map(|document| serde_json::to_vec(document).unwrap())
            .unwrap_or_default(),
    }
}

#[tokio::test]
async fn fresh_profile_uses_cache_without_network_request() {
    let directory = tempfile::tempdir().unwrap();
    let store = stored_profile(&directory, 100);
    let transport = Arc::new(MockTransport {
        responses: Mutex::new(VecDeque::new()),
        requests: Mutex::new(Vec::new()),
        reachable: false,
    });
    let client = ManagedDiscoveryClient::with_transport(transport.clone());

    let resolved = client.resolve_at(&store, "crab.build", 150).await.unwrap();

    assert_eq!(resolved.cache_status, DiscoveryCacheStatus::Fresh);
    assert!(transport.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn expired_profile_revalidates_with_etag_and_persists_retrieval_time() {
    let directory = tempfile::tempdir().unwrap();
    let store = stored_profile(&directory, 100);
    let transport = Arc::new(MockTransport {
        responses: Mutex::new(VecDeque::from([Ok(response(
            StatusCode::NOT_MODIFIED,
            None,
        ))])),
        requests: Mutex::new(Vec::new()),
        reachable: false,
    });
    let client = ManagedDiscoveryClient::with_transport(transport.clone());

    let resolved = client.resolve_at(&store, "crab.build", 161).await.unwrap();

    assert_eq!(resolved.cache_status, DiscoveryCacheStatus::Revalidated);
    let requests = transport.requests.lock().unwrap();
    assert_eq!(
        requests[0].endpoint.as_str(),
        "https://crab.build/.well-known/crab"
    );
    assert_eq!(requests[0].if_none_match.as_deref(), Some("\"old\""));
    drop(requests);
    let cached = store
        .load("crab.build")
        .unwrap()
        .unwrap()
        .discovery
        .unwrap();
    assert_eq!(cached.retrieved_at_unix_seconds, 161);
    assert_eq!(cached.etag.as_deref(), Some("\"new\""));
}

#[tokio::test]
async fn changed_authority_fails_closed_and_retains_cached_profile() {
    let directory = tempfile::tempdir().unwrap();
    let store = stored_profile(&directory, 100);
    let changed = document("other.example");
    let transport = Arc::new(MockTransport {
        responses: Mutex::new(VecDeque::from([Ok(response(
            StatusCode::OK,
            Some(&changed),
        ))])),
        requests: Mutex::new(Vec::new()),
        reachable: true,
    });
    let client = ManagedDiscoveryClient::with_transport(transport);

    assert!(client.resolve_at(&store, "crab.build", 161).await.is_err());
    let cached = store
        .load("crab.build")
        .unwrap()
        .unwrap()
        .discovery
        .unwrap();
    assert_eq!(cached.document.authority, "crab.build");
    assert_eq!(cached.retrieved_at_unix_seconds, 100);
}

#[tokio::test]
async fn bounded_stale_requires_reachable_pinned_api_origin() {
    let directory = tempfile::tempdir().unwrap();
    let store = stored_profile(&directory, 100);
    let transport = Arc::new(MockTransport {
        responses: Mutex::new(VecDeque::from([Err(
            AuthError::ManagedDiscoveryUnavailable {
                authority: "crab.build".to_owned(),
            },
        )])),
        requests: Mutex::new(Vec::new()),
        reachable: true,
    });
    let client = ManagedDiscoveryClient::with_transport(transport);

    let resolved = client.resolve_at(&store, "crab.build", 200).await.unwrap();

    assert_eq!(resolved.cache_status, DiscoveryCacheStatus::Stale);
}

#[tokio::test]
async fn stale_profile_beyond_bound_fails_even_when_origin_is_reachable() {
    let directory = tempfile::tempdir().unwrap();
    let store = stored_profile(&directory, 100);
    let transport = Arc::new(MockTransport {
        responses: Mutex::new(VecDeque::from([Err(
            AuthError::ManagedDiscoveryUnavailable {
                authority: "crab.build".to_owned(),
            },
        )])),
        requests: Mutex::new(Vec::new()),
        reachable: true,
    });
    let client = ManagedDiscoveryClient::with_transport(transport);

    assert!(
        client
            .resolve_at(&store, "crab.build", 100 + 60 + MAX_STALE_SECONDS + 1)
            .await
            .is_err()
    );
}

#[test]
fn cache_control_parses_only_numeric_max_age() {
    assert_eq!(cache_max_age("public, max-age=3600"), Some(3600));
    assert_eq!(cache_max_age("public, max-age=forever"), None);
}
