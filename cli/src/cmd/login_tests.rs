use super::*;
use std::path::PathBuf;

#[test]
fn resolve_provider_uses_override() {
    let configured = AuthProvider::Static;
    let result = resolve_provider(Some("aws-oidc".into()), configured).unwrap();
    assert_eq!(result, AuthProvider::AwsOidc);
}

#[test]
fn resolve_provider_falls_back_to_configured() {
    let configured = AuthProvider::AzureEntra;
    let result = resolve_provider(None, configured).unwrap();
    assert_eq!(result, AuthProvider::AzureEntra);
}

#[test]
fn resolve_provider_rejects_unknown() {
    let configured = AuthProvider::Static;
    let result = resolve_provider(Some("bogus".into()), configured);
    assert!(result.is_err());
}

#[test]
fn parse_provider_all_variants() {
    assert_eq!(parse_provider("aws-oidc").unwrap(), AuthProvider::AwsOidc);
    assert_eq!(
        parse_provider("gcp-workload-identity").unwrap(),
        AuthProvider::GcpWorkloadIdentity
    );
    assert_eq!(
        parse_provider("azure-entra").unwrap(),
        AuthProvider::AzureEntra
    );
    assert_eq!(parse_provider("crab-auth").unwrap(), AuthProvider::CrabAuth);
    assert_eq!(parse_provider("static").unwrap(), AuthProvider::Static);
    assert_eq!(parse_provider("none").unwrap(), AuthProvider::None);
}

#[test]
fn parse_provider_rejects_removed_names() {
    assert!(parse_provider("removed-enterprise-auth").is_err());
}

#[test]
fn validate_login_rejects_static() {
    assert!(validate_login_provider(AuthProvider::Static).is_err());
}

#[test]
fn validate_login_rejects_none() {
    assert!(validate_login_provider(AuthProvider::None).is_err());
}

#[test]
fn validate_login_accepts_oidc_providers() {
    assert!(validate_login_provider(AuthProvider::AwsOidc).is_ok());
    assert!(validate_login_provider(AuthProvider::GcpWorkloadIdentity).is_ok());
    assert!(validate_login_provider(AuthProvider::AzureEntra).is_ok());
    assert!(validate_login_provider(AuthProvider::CrabAuth).is_ok());
}

#[test]
fn expand_tilde_with_home() {
    // Just verify it doesn't panic and returns a PathBuf.
    let result = expand_token_cache_path("~/.config/crab/tokens/");
    assert!(!result.as_os_str().is_empty());
}

#[test]
fn expand_tilde_without_tilde() {
    let result = expand_token_cache_path("/absolute/path");
    assert_eq!(result, PathBuf::from("/absolute/path"));
}

#[test]
fn auth_provider_as_str_round_trips() {
    let variants = [
        (AuthProvider::AwsOidc, "aws-oidc"),
        (AuthProvider::GcpWorkloadIdentity, "gcp-workload-identity"),
        (AuthProvider::AzureEntra, "azure-entra"),
        (AuthProvider::CrabAuth, "crab-auth"),
        (AuthProvider::Static, "static"),
        (AuthProvider::None, "none"),
    ];
    for (variant, expected) in variants {
        assert_eq!(variant.as_str(), expected);
        assert_eq!(variant.to_string(), expected);
    }
}
