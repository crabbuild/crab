use super::*;
use std::path::PathBuf;

#[test]
fn format_unix_timestamp_known_date() {
    // 2026-04-24T17:30:00Z = 1777076400 (approx)
    // Use a well-known epoch: 2024-01-01T00:00:00Z = 1704067200
    let ts = 1704067200;
    assert_eq!(format_unix_timestamp(ts), "2024-01-01T00:00:00Z");
}

#[test]
fn format_unix_timestamp_epoch() {
    assert_eq!(format_unix_timestamp(0), "1970-01-01T00:00:00Z");
}

#[test]
fn parse_iso_round_trip() {
    let ts = 1704067200u64;
    let iso = format_unix_timestamp(ts);
    let parsed = parse_iso_timestamp(&iso).unwrap();
    assert_eq!(parsed, ts);
}

#[test]
fn parse_token_expiry_valid() {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    // Token that expires far in the future.
    let exp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 3600;
    let claims = format!(r#"{{"sub":"u1","exp":{exp}}}"#);
    let header = URL_SAFE_NO_PAD.encode(b"{\"alg\":\"RS256\"}");
    let payload = URL_SAFE_NO_PAD.encode(claims.as_bytes());
    let jwt = format!("{header}.{payload}.sig");

    let (expiry_str, is_expired) = parse_token_expiry(&jwt);
    assert!(expiry_str.is_some());
    assert!(!is_expired);
}

#[test]
fn parse_token_expiry_expired() {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let exp = 1000u64; // way in the past
    let claims = format!(r#"{{"sub":"u1","exp":{exp}}}"#);
    let header = URL_SAFE_NO_PAD.encode(b"{\"alg\":\"RS256\"}");
    let payload = URL_SAFE_NO_PAD.encode(claims.as_bytes());
    let jwt = format!("{header}.{payload}.sig");

    let (expiry_str, is_expired) = parse_token_expiry(&jwt);
    assert!(expiry_str.is_some());
    assert!(is_expired);
}

#[test]
fn parse_token_expiry_no_exp_claim() {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let claims = r#"{"sub":"u1"}"#;
    let header = URL_SAFE_NO_PAD.encode(b"{\"alg\":\"RS256\"}");
    let payload = URL_SAFE_NO_PAD.encode(claims.as_bytes());
    let jwt = format!("{header}.{payload}.sig");

    let (expiry_str, is_expired) = parse_token_expiry(&jwt);
    assert!(expiry_str.is_none());
    assert!(is_expired);
}

#[test]
fn parse_token_expiry_malformed_jwt() {
    let (expiry_str, is_expired) = parse_token_expiry("not-a-jwt");
    assert!(expiry_str.is_none());
    assert!(is_expired);
}

#[test]
fn collect_settings_aws() {
    let mut config = Config::default();
    config.auth.provider = AuthProvider::AwsOidc;
    config.auth.aws.role_arn = Some("arn:aws:iam::123:role/test".into());
    config.auth.aws.region = Some("us-west-2".into());

    let settings = collect_provider_settings(AuthProvider::AwsOidc, &config);
    assert_eq!(settings.len(), 2);
    assert_eq!(settings[0].key, "AWS role");
    assert_eq!(settings[1].key, "Region");
}

#[test]
fn collect_settings_none_is_empty() {
    let config = Config::default();
    let settings = collect_provider_settings(AuthProvider::None, &config);
    assert!(settings.is_empty());
}

#[test]
fn expand_tilde_with_home() {
    let result = expand_token_cache_path("~/.config/crab/tokens/");
    assert!(!result.as_os_str().is_empty());
}

#[test]
fn expand_tilde_without_tilde() {
    let result = expand_token_cache_path("/absolute/path");
    assert_eq!(result, PathBuf::from("/absolute/path"));
}
