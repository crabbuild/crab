use super::*;
use crate::managed::{AuthFlow, CapabilityName, DiscoveryCache, OidcClientDiscovery};

fn discovery(authority: &str) -> DiscoveryDocument {
    DiscoveryDocument {
        schema_version: 1,
        authority: authority.to_owned(),
        api_base: format!("https://api.{authority}/v1"),
        api_versions: vec![1],
        oidc: OidcClientDiscovery {
            issuer: format!("https://identity.{authority}"),
            client_id: "crab-cli".to_owned(),
            scopes: vec!["openid".to_owned(), "offline_access".to_owned()],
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

#[test]
fn store_round_trip_is_keyed_by_exact_authority_and_contains_no_tokens() {
    let directory = tempfile::tempdir().unwrap();
    let store = ServiceProfileStore::new(directory.path().to_path_buf());
    let mut profile = ServiceProfile::new("code.corp.example", ServiceTrust::default()).unwrap();
    profile.discovery = Some(CachedDiscovery {
        document: discovery("code.corp.example"),
        retrieved_at_unix_seconds: 123,
        etag: Some("\"discovery-v1\"".to_owned()),
    });

    store.store(&profile).unwrap();

    assert_eq!(store.load("code.corp.example").unwrap(), Some(profile));
    assert!(store.load("other.corp.example").unwrap().is_none());
    let body = fs::read_to_string(directory.path().join("code.corp.example.json")).unwrap();
    assert!(!body.contains("token"));
    assert!(!body.contains("credential"));
}

#[test]
fn profile_rejects_authority_alias_origin_and_relative_ca() {
    let mut profile = ServiceProfile::new("code.corp.example", ServiceTrust::default()).unwrap();
    profile.discovery_origin = "https://alias.corp.example".to_owned();
    assert!(profile.validate().is_err());

    profile.discovery_origin = "https://code.corp.example".to_owned();
    profile.trust.enterprise_ca = Some(EnterpriseCaReference {
        pem_file: PathBuf::from("corp-ca.pem"),
    });
    assert!(profile.validate().is_err());

    profile.trust.enterprise_ca = None;
    profile.trust.system_roots = false;
    assert!(profile.validate().is_err());
}

#[test]
fn profile_origin_requires_canonical_https_root() {
    assert_eq!(
        ServiceProfile::from_origin("https://crab.build", ServiceTrust::default())
            .unwrap()
            .authority,
        "crab.build"
    );
    assert!(ServiceProfile::from_origin("http://crab.build", ServiceTrust::default()).is_err());
    assert!(ServiceProfile::from_origin("https://Crab.Build", ServiceTrust::default()).is_err());
    assert!(
        ServiceProfile::from_origin("https://crab.build/api", ServiceTrust::default()).is_err()
    );
}

#[test]
fn load_rejects_profile_stored_under_another_authority() {
    let directory = tempfile::tempdir().unwrap();
    let profile = ServiceProfile::new("code.corp.example", ServiceTrust::default()).unwrap();
    fs::write(
        directory.path().join("other.corp.example.json"),
        serde_json::to_vec(&profile).unwrap(),
    )
    .unwrap();
    let store = ServiceProfileStore::new(directory.path().to_path_buf());

    assert!(store.load("other.corp.example").is_err());
}

#[test]
fn cached_discovery_freshness_saturates_clock_skew() {
    let cached = CachedDiscovery {
        document: discovery("crab.build"),
        retrieved_at_unix_seconds: 100,
        etag: None,
    };

    assert!(cached.is_fresh_at(99));
    assert!(cached.is_fresh_at(160));
    assert!(!cached.is_fresh_at(161));
}

#[test]
fn active_profile_selection_round_trips_without_token_material() {
    let directory = tempfile::tempdir().unwrap();
    let store = ServiceProfileStore::new(directory.path().to_path_buf());
    let profile = ServiceProfile::new("crab.build", ServiceTrust::default()).unwrap();
    store.store(&profile).unwrap();

    store.set_active("crab.build").unwrap();

    assert_eq!(store.active().unwrap(), Some(profile));
    let selector = fs::read_to_string(directory.path().join("active.json")).unwrap();
    assert!(!selector.contains("token"));
}

#[test]
fn installed_profiles_are_sorted_and_exclude_the_active_selector() {
    let directory = tempfile::tempdir().unwrap();
    let store = ServiceProfileStore::new(directory.path().to_path_buf());
    let hosted = ServiceProfile::new("crab.build", ServiceTrust::default()).unwrap();
    let enterprise = ServiceProfile::new("code.corp.example", ServiceTrust::default()).unwrap();
    store.store(&hosted).unwrap();
    store.store(&enterprise).unwrap();
    store.set_active("crab.build").unwrap();

    let authorities = store
        .list()
        .unwrap()
        .into_iter()
        .map(|profile| profile.authority)
        .collect::<Vec<_>>();

    assert_eq!(authorities, vec!["code.corp.example", "crab.build"]);
}

#[test]
fn managed_token_keys_and_profile_directory_are_isolated() {
    assert_eq!(
        managed_token_cache_key("code.corp.example").unwrap(),
        "managed-code.corp.example"
    );
    assert_eq!(
        service_profile_directory(Path::new("/config/crab/tokens")),
        PathBuf::from("/config/crab/service-profiles")
    );
}

#[test]
fn repository_classification_uses_reserved_and_exact_profile_authorities() {
    let directory = tempfile::tempdir().unwrap();
    let store = ServiceProfileStore::new(directory.path().to_path_buf());
    let profile = ServiceProfile::new("code.corp.example", ServiceTrust::default()).unwrap();
    store.store(&profile).unwrap();

    let hosted = store
        .classify_repository_url("crab://crab.build/acme/models")
        .unwrap();
    let enterprise = store
        .classify_repository_url("crab://code.corp.example/acme/models")
        .unwrap();
    let direct = store
        .classify_repository_url("crab://customer-bucket/acme/models")
        .unwrap();

    assert!(matches!(hosted, crab_git::RepositoryLocator::Managed(_)));
    assert!(matches!(
        enterprise,
        crab_git::RepositoryLocator::Managed(_)
    ));
    assert!(matches!(direct, crab_git::RepositoryLocator::Direct(_)));
}
