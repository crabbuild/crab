use super::*;
use crab_sdk::Client;
use serde_json::json;

fn configuration(text: &str) -> UserConfiguration {
    UserConfiguration(toml::from_str(text).unwrap())
}

fn saved_s3(endpoint: &str) -> Connection {
    serde_json::from_value(json!({
        "bucket": "desktop-models",
        "region": "us-east-1",
        "endpoint": endpoint,
        "credentials": {
            "provider": "s3",
            "access_key_id": "fixture",
            "secret_access_key": "fixture",
        }
    }))
    .unwrap()
}

#[test]
fn cdn_binding_matches_provider_account_and_exact_prefix() {
    let config = configuration(
        r#"
            [[cdn]]
            origin = "s3://desktop-models"
            export_origin = "s3://approved-export"
            repo_prefix = "org/repo"
            base_url = "https://aws.example.com"
            access = "public"

            [[cdn]]
            origin = "gs://desktop-models"
            export_origin = "gs://approved-export"
            repo_prefix = "org/repo"
            base_url = "https://google.example.com"
            access = "public"

            [[cdn]]
            origin = "https://first.blob.core.windows.net/desktop-models"
            export_origin = "https://firstexport.blob.core.windows.net/approved-export"
            repo_prefix = "org/repo"
            base_url = "https://gateway.example.com/crab"
            access = "public"
        "#,
    );
    for origin in [
        "s3://desktop-models",
        "gs://desktop-models",
        "https://first.blob.core.windows.net/desktop-models",
    ] {
        assert!(
            config
                .cdn_options(origin, "org/repo", true)
                .unwrap()
                .is_some()
        );
        assert!(
            config
                .cdn_options(origin, "org/repo2", true)
                .unwrap()
                .is_none()
        );
    }
    assert!(
        config
            .cdn_options(
                "https://second.blob.core.windows.net/desktop-models",
                "org/repo",
                true,
            )
            .unwrap()
            .is_none()
    );
}

#[test]
fn cdn_options_reject_aliases_of_the_same_viewer_path() {
    let config = configuration(
        r#"
            [[cdn]]
            origin = "s3://desktop-models"
            export_origin = "s3://approved-export"
            repo_prefix = "org/repo"
            base_url = "https://edge.example.com"
            access = "public"

            [[cdn]]
            origin = "gs://desktop-models"
            export_origin = "gs://approved-export"
            repo_prefix = "repo"
            base_url = "https://edge.example.com/org"
            access = "public"
        "#,
    );
    assert!(
        config
            .cdn_options("s3://desktop-models", "org/repo", false)
            .unwrap_err()
            .to_string()
            .contains("viewer path is bound more than once")
    );
}

#[test]
fn private_cdn_requires_default_mode_and_a_trusted_user_issuer() {
    let binding = r#"
            [[cdn]]
            origin = "gs://desktop-models"
            repo_prefix = "org/repo"
            base_url = "https://google.example.com"
        "#;
    let config = configuration(binding);
    assert!(
        config
            .cdn_options("gs://desktop-models", "org/repo", false)
            .is_err()
    );

    let fixture = tempfile::tempdir().unwrap();
    let cache = fixture.path().join("tokens");
    let config = configuration(&format!(
        r#"
            [auth]
            provider = "crab-auth"
            storage_provider = "gcs"
            auth_endpoint = "https://auth.example.com/v1/credentials"
            issuer_url = "https://oidc.example.com"
            client_id = "desktop-fixture"
            token_cache_path = {:?}
            {binding}
        "#,
        cache.to_str().unwrap(),
    ));
    assert_eq!(config.direct_provider().unwrap(), StorageProviderKind::Gcs);
    assert!(
        config
            .cdn_options("gs://desktop-models", "org/repo", false)
            .unwrap()
            .is_some()
    );
    assert!(
        config
            .cdn_options("gs://desktop-models", "org/repo", true)
            .is_err()
    );
}

#[tokio::test]
async fn browse_builder_rejects_a_matching_binding_on_a_custom_endpoint() {
    let config = configuration(
        r#"
            [[cdn]]
            origin = "s3://desktop-models"
            export_origin = "s3://approved-export"
            repo_prefix = "org/repo"
            base_url = "https://edge.example.com"
            access = "public"
        "#,
    );
    let connection = saved_s3("https://custom.example.com");
    let fixture = tempfile::tempdir().unwrap();
    let target = |url| {
        config.select(
            url,
            fixture.path().join("tokens"),
            Some(&connection),
            Client::builder(),
        )
    };
    let (builder, _) = target("s3://desktop-models/org/repo").unwrap();
    let error = builder.build().err().unwrap();
    assert!(
        error
            .to_string()
            .contains("does not match the selected native origin")
    );
    let (builder, _) = target("s3://desktop-models/org/other").unwrap();
    builder.build().unwrap().close().await.unwrap();
}

#[test]
fn browse_builder_keeps_managed_authority_out_of_direct_bindings() {
    use crab_auth::managed::{
        ServiceProfile, ServiceProfileStore, ServiceTrust, service_profile_directory,
    };

    let fixture = tempfile::tempdir().unwrap();
    let cache = fixture.path().join("tokens");
    let profiles = ServiceProfileStore::new(service_profile_directory(&cache));
    profiles
        .store(&ServiceProfile::new("desktop-models", ServiceTrust::default()).unwrap())
        .unwrap();
    // Direct CDN settings are irrelevant once the managed authority is selected.
    let config = configuration(r#"cdn = "invalid direct config""#);
    let url = "crab://desktop-models/org/repo";
    assert!(
        config
            .select(url, cache.clone(), None, Client::builder())
            .is_ok()
    );
    assert!(
        config
            .select(url, cache, Some(&saved_s3("")), Client::builder())
            .is_err()
    );
}
