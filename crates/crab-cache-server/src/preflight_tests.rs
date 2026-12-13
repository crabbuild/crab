use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::time::Duration;

use super::*;
use crate::config::{AuthConfig, DedupScope, MutablePathMode, TlsConfig};

fn test_config(cache_root: std::path::PathBuf, origin_url: String) -> CacheServerConfig {
    CacheServerConfig {
        listen_addr: "127.0.0.1:0".parse::<SocketAddr>().unwrap(),
        tls: None,
        auth: AuthConfig::Psk {
            key_hash: *blake3::hash(b"secret").as_bytes(),
        },
        origin_url,
        cache_root,
        max_cache_bytes: 1024 * 1024,
        dedup_scope: DedupScope::All,
        drain_timeout: Duration::from_secs(1),
        mutable_path_mode: MutablePathMode::Strict,
        high_water_ratio: 0.95,
        low_water_ratio: 0.90,
        policy_path: None,
    }
}

#[tokio::test]
async fn preflight_opens_local_origin_and_cache_stack() {
    let tempdir = tempfile::tempdir().unwrap();
    let origin_dir = tempdir.path().join("origin");
    let cache_root = tempdir.path().join("cache");
    std::fs::create_dir_all(&origin_dir).unwrap();
    let origin_url = url::Url::from_directory_path(&origin_dir)
        .unwrap()
        .to_string();

    let report = run_preflight(test_config(cache_root, origin_url)).await;

    assert_ne!(report.status, PreflightStatus::Fail);
    assert!(
        report
            .checks
            .iter()
            .any(|check| check.name == "startup components" && check.status == PreflightStatus::Ok)
    );
    assert!(
        report
            .checks
            .iter()
            .any(|check| check.name == "origin" && check.status == PreflightStatus::Ok)
    );
    assert_eq!(
        report.summary.unwrap().max_object_bytes,
        MAX_CACHE_OBJECT_BYTES as u64
    );
}

#[tokio::test]
async fn preflight_fails_invalid_authorization_policy() {
    let tempdir = tempfile::tempdir().unwrap();
    let origin_dir = tempdir.path().join("origin");
    let cache_root = tempdir.path().join("cache");
    let policy_path = tempdir.path().join("policy.yaml");
    std::fs::create_dir_all(&origin_dir).unwrap();
    std::fs::write(
        &policy_path,
        r#"
rules:
  - principal: "psk-client"
    repos: [".crab"]
    actions: ["read", "admn"]
"#,
    )
    .unwrap();
    let origin_url = url::Url::from_directory_path(&origin_dir)
        .unwrap()
        .to_string();
    let mut config = test_config(cache_root, origin_url);
    config.policy_path = Some(policy_path);

    let report = run_preflight(config).await;

    assert_eq!(report.status, PreflightStatus::Fail);
    let check = report
        .checks
        .iter()
        .find(|check| check.name == "startup components")
        .unwrap();
    assert_eq!(check.status, PreflightStatus::Fail);
    assert!(check.detail.contains("unknown action"));
}

#[tokio::test]
async fn preflight_reports_policy_diagnostics_without_principals() {
    let tempdir = tempfile::tempdir().unwrap();
    let origin_dir = tempdir.path().join("origin");
    let cache_root = tempdir.path().join("cache");
    let policy_path = tempdir.path().join("policy.yaml");
    std::fs::create_dir_all(&origin_dir).unwrap();
    std::fs::write(
        &policy_path,
        r#"
rules:
  - principal: "psk-client"
    repos: [".crab", "org/allowed/*"]
    actions: ["read", "dedup"]
"#,
    )
    .unwrap();
    let origin_url = url::Url::from_directory_path(&origin_dir)
        .unwrap()
        .to_string();
    let mut config = test_config(cache_root, origin_url);
    config.policy_path = Some(policy_path);

    let report = run_preflight(config).await;

    assert_ne!(report.status, PreflightStatus::Fail);
    let diagnostics = report
        .summary
        .as_ref()
        .unwrap()
        .policy_diagnostics
        .as_ref()
        .unwrap();
    assert_eq!(diagnostics.rule_count, 1);
    assert_eq!(diagnostics.repo_pattern_count, 2);
    assert_eq!(
        diagnostics.actions,
        vec!["read".to_string(), "dedup".to_string()]
    );
    let check = report
        .checks
        .iter()
        .find(|check| check.name == "authorization policy")
        .unwrap();
    assert_eq!(check.status, PreflightStatus::Ok);
    assert!(check.detail.contains("rules 1"));
    assert!(check.detail.contains("repo patterns 2"));
    assert!(!check.detail.contains("psk-client"));
    let json = serde_json::to_string(&report).unwrap();
    assert!(json.contains("policy_diagnostics"));
    assert!(!json.contains("psk-client"));
}

#[test]
fn redacts_origin_url_userinfo() {
    assert_eq!(
        redact_url("https://user:secret@example.com/path/to/bucket"),
        "https://<redacted>@example.com/path/to/bucket"
    );
}

#[test]
fn report_status_fails_when_any_check_fails() {
    let report = CacheServerPreflightReport::from_checks(
        None,
        vec![
            PreflightCheck::ok("a", "ok"),
            PreflightCheck::fail("b", PreflightIssue::ConfigInvalid, "failed"),
        ],
    );

    assert_eq!(report.status, PreflightStatus::Fail);
    assert!(!report.is_success());
}

#[test]
fn non_ok_checks_serialize_issue_code_and_remediation() {
    let report = CacheServerPreflightReport::from_checks(
        None,
        vec![
            PreflightCheck::ok("a", "ok"),
            PreflightCheck::warn("b", PreflightIssue::TlsNotConfigured, "warned"),
        ],
    );

    let json = serde_json::to_value(&report).unwrap();
    assert!(json["checks"][0].get("code").is_none());
    assert_eq!(json["checks"][1]["code"], "tls_not_configured");
    assert!(
        json["checks"][1]["remediation"]
            .as_str()
            .unwrap()
            .contains("Enable [tls]")
    );
}

fn preflight_summary_for_mode(mutable_path_mode: &'static str) -> PreflightSummary {
    PreflightSummary {
        listen_addr: "127.0.0.1:0".to_string(),
        tls: "plain_http",
        auth: "psk",
        policy: "configured",
        policy_diagnostics: None,
        origin_url: "file:///origin".to_string(),
        cache_root: "/cache".to_string(),
        max_cache_bytes: 1024,
        max_object_bytes: MAX_CACHE_OBJECT_BYTES as u64,
        current_cache_bytes: Some(0),
        dedup_scope: "all".to_string(),
        mutable_path_mode,
    }
}

fn report_for_enterprise_checks(checks: Vec<PreflightCheck>) -> CacheServerPreflightReport {
    CacheServerPreflightReport::from_checks(Some(preflight_summary_for_mode("strict")), checks)
}

fn codes(report: &CacheServerPreflightReport) -> BTreeSet<&'static str> {
    report
        .checks
        .iter()
        .filter_map(|check| check.code)
        .collect()
}

#[test]
fn enterprise_profile_rejects_untrusted_boundary_and_missing_policy() {
    let report = report_for_enterprise_checks(vec![
        PreflightCheck::warn("tls", PreflightIssue::TlsNotConfigured, "plain"),
        PreflightCheck::warn("auth", PreflightIssue::AuthPskPlainHttp, "plain psk"),
        PreflightCheck::warn(
            "authorization policy",
            PreflightIssue::PolicyNotConfigured,
            "open",
        ),
    ]);

    let report = apply_preflight_profile(
        report,
        PreflightProfileOptions {
            profile: PreflightProfile::Enterprise,
            trusted_proxy_boundary: false,
        },
    );

    let codes = codes(&report);
    assert_eq!(report.status, PreflightStatus::Fail);
    assert!(codes.contains(PreflightIssue::EnterpriseTrustedBoundaryRequired.code()));
    assert!(codes.contains(PreflightIssue::EnterprisePolicyRequired.code()));
}

#[test]
fn enterprise_profile_accepts_explicit_proxy_boundary() {
    let report = report_for_enterprise_checks(vec![
        PreflightCheck::warn("tls", PreflightIssue::TlsNotConfigured, "plain"),
        PreflightCheck::warn("auth", PreflightIssue::AuthPskPlainHttp, "plain psk"),
    ]);

    let report = apply_preflight_profile(
        report,
        PreflightProfileOptions {
            profile: PreflightProfile::Enterprise,
            trusted_proxy_boundary: true,
        },
    );

    assert_eq!(report.status, PreflightStatus::Warn);
    assert!(report.checks.iter().any(|check| {
        check.name == "enterprise profile" && check.status == PreflightStatus::Ok
    }));
    assert!(!codes(&report).contains(PreflightIssue::EnterpriseTrustedBoundaryRequired.code()));
}

#[test]
fn enterprise_profile_rejects_bearer_and_transparent_mutable_paths() {
    let report = CacheServerPreflightReport::from_checks(
        Some(preflight_summary_for_mode("transparent")),
        vec![PreflightCheck::warn(
            "auth",
            PreflightIssue::AuthBearerTrustedOnly,
            "bearer",
        )],
    );

    let report = apply_preflight_profile(
        report,
        PreflightProfileOptions {
            profile: PreflightProfile::Enterprise,
            trusted_proxy_boundary: true,
        },
    );

    let codes = codes(&report);
    assert_eq!(report.status, PreflightStatus::Fail);
    assert!(codes.contains(PreflightIssue::EnterpriseAuthEnforcementRequired.code()));
    assert!(codes.contains(PreflightIssue::EnterpriseStrictMutablePathsRequired.code()));
}

#[test]
fn enterprise_profile_json_contract_rejects_weak_startup_posture() {
    let mut summary = preflight_summary_for_mode("transparent");
    summary.policy = "not_configured";
    let report = CacheServerPreflightReport::from_checks(
        Some(summary),
        vec![
            PreflightCheck::warn("tls", PreflightIssue::TlsNotConfigured, "plain"),
            PreflightCheck::warn("auth", PreflightIssue::AuthPskPlainHttp, "plain psk"),
            PreflightCheck::warn(
                "authorization policy",
                PreflightIssue::PolicyNotConfigured,
                "open",
            ),
        ],
    );

    let report = apply_preflight_profile(
        report,
        PreflightProfileOptions {
            profile: PreflightProfile::Enterprise,
            trusted_proxy_boundary: false,
        },
    );
    let json = serde_json::to_value(&report).unwrap();
    let checks: Vec<_> = json["checks"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|check| {
            Some(serde_json::json!({
                "name": check.get("name")?.as_str()?,
                "status": check.get("status")?.as_str()?,
                "code": check.get("code")?.as_str()?,
                "has_remediation": !check.get("remediation")?.as_str()?.is_empty(),
            }))
        })
        .collect();

    assert_eq!(json["status"], "fail");
    assert_eq!(json["summary"]["tls"], "plain_http");
    assert_eq!(json["summary"]["auth"], "psk");
    assert_eq!(json["summary"]["policy"], "not_configured");
    assert_eq!(json["summary"]["mutable_path_mode"], "transparent");
    assert_eq!(
        checks,
        vec![
            serde_json::json!({
                "name": "tls",
                "status": "warn",
                "code": "tls_not_configured",
                "has_remediation": true,
            }),
            serde_json::json!({
                "name": "auth",
                "status": "warn",
                "code": "auth_psk_plain_http",
                "has_remediation": true,
            }),
            serde_json::json!({
                "name": "authorization policy",
                "status": "warn",
                "code": "policy_not_configured",
                "has_remediation": true,
            }),
            serde_json::json!({
                "name": "enterprise trusted boundary",
                "status": "fail",
                "code": "enterprise_trusted_boundary_required",
                "has_remediation": true,
            }),
            serde_json::json!({
                "name": "enterprise authorization policy",
                "status": "fail",
                "code": "enterprise_policy_required",
                "has_remediation": true,
            }),
            serde_json::json!({
                "name": "enterprise mutable path mode",
                "status": "fail",
                "code": "enterprise_strict_mutable_paths_required",
                "has_remediation": true,
            }),
        ]
    );
}

#[test]
fn issue_registry_codes_are_unique_and_documented() {
    let docs = include_str!(
        "../../../packages/web/content/docs/cli/cache-service/server-configuration.mdx"
    );
    let mut codes = BTreeSet::new();

    for issue in PreflightIssue::ALL {
        let code = issue.code();
        assert!(codes.insert(code), "duplicate preflight issue code {code}");
        assert!(
            !issue.remediation().is_empty(),
            "missing remediation for preflight issue code {code}"
        );
        assert!(
            docs.contains(&format!("`{code}`")),
            "server configuration docs missing preflight issue code {code}"
        );
    }
}

#[tokio::test]
async fn tls_check_warns_when_tls_is_not_configured() {
    let config = test_config(std::path::PathBuf::from("/cache"), "file:///origin".into());

    let check = check_tls(&config).await;

    assert_eq!(check.status, PreflightStatus::Warn);
    assert_eq!(check.code, Some("tls_not_configured"));
    assert!(check.detail.contains("no TLS configured"));
}

#[test]
fn auth_check_warns_for_psk_without_tls() {
    let config = test_config(std::path::PathBuf::from("/cache"), "file:///origin".into());

    let check = auth_check(&config);

    assert_eq!(check.status, PreflightStatus::Warn);
    assert_eq!(check.code, Some("auth_psk_plain_http"));
    assert!(check.detail.contains("plain HTTP"));
}

#[test]
fn auth_check_reports_psk_ok_when_tls_is_configured() {
    let mut config = test_config(std::path::PathBuf::from("/cache"), "file:///origin".into());
    config.tls = Some(TlsConfig {
        cert_path: "/tls/server.pem".into(),
        key_path: "/tls/server-key.pem".into(),
        client_ca_path: None,
    });

    let check = auth_check(&config);

    assert_eq!(check.status, PreflightStatus::Ok);
    assert_eq!(check.code, None);
    assert!(check.detail.contains("with TLS"));
}

#[test]
fn auth_check_reports_native_mtls_when_client_ca_is_configured() {
    let mut config = test_config(std::path::PathBuf::from("/cache"), "file:///origin".into());
    config.auth = AuthConfig::Mtls;
    config.tls = Some(TlsConfig {
        cert_path: "/tls/server.pem".into(),
        key_path: "/tls/server-key.pem".into(),
        client_ca_path: Some("/tls/client-ca.pem".into()),
    });

    let check = auth_check(&config);

    assert_eq!(check.status, PreflightStatus::Ok);
    assert!(check.detail.contains("mtls-sha256"));
}

#[test]
fn auth_check_warns_for_proxy_mtls() {
    let mut config = test_config(std::path::PathBuf::from("/cache"), "file:///origin".into());
    config.auth = AuthConfig::Mtls;

    let check = auth_check(&config);

    assert_eq!(check.status, PreflightStatus::Warn);
    assert_eq!(check.code, Some("auth_proxy_mtls_header_trust"));
    assert!(check.detail.contains("x-client-cn"));
}
