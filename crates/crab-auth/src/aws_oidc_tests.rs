use super::*;

fn config(region: &str) -> AwsOidcConfig {
    AwsOidcConfig {
        role_arn: "arn:aws:iam::123456789012:role/test".into(),
        region: region.into(),
        session_duration_secs: 3600,
        issuer_url: "https://idp.example.com".into(),
        client_id: "test-client".into(),
        token_cache_path: tempfile::NamedTempFile::new()
            .unwrap()
            .path()
            .to_string_lossy()
            .into_owned(),
    }
}

#[test]
fn session_name_hashes_email() {
    let name = AwsOidcProvider::session_name(Some("alice@example.com"));

    assert!(name.starts_with("crab-"));
    assert_eq!(name.len(), 5 + 12);
    assert_eq!(
        name,
        AwsOidcProvider::session_name(Some("alice@example.com"))
    );
}

#[test]
fn session_name_different_emails_differ() {
    let a = AwsOidcProvider::session_name(Some("alice@example.com"));
    let b = AwsOidcProvider::session_name(Some("bob@example.com"));

    assert_ne!(a, b);
}

#[test]
fn session_name_none_uses_unknown() {
    let name = AwsOidcProvider::session_name(None);

    assert_eq!(name, AwsOidcProvider::session_name(Some("unknown")));
}

#[test]
fn extract_xml_tag_basic() {
    let xml = "<Root><AccessKeyId>AKIA123</AccessKeyId></Root>";

    assert_eq!(extract_xml_tag(xml, "AccessKeyId"), Some("AKIA123".into()));
}

#[test]
fn parse_sts_response_success() {
    let xml = r#"
<AssumeRoleWithWebIdentityResponse>
  <AssumeRoleWithWebIdentityResult>
    <Credentials>
      <AccessKeyId>ASIAXXXXXXXXXXX</AccessKeyId>
      <SecretAccessKey>wJalrXUtnFEMI/K7MDENG</SecretAccessKey>
      <SessionToken>FwoGZXIvYXdzEBY</SessionToken>
      <Expiration>2026-04-24T18:00:00Z</Expiration>
    </Credentials>
  </AssumeRoleWithWebIdentityResult>
</AssumeRoleWithWebIdentityResponse>"#;

    let creds = parse_sts_response(xml, "us-west-2").unwrap();

    match creds {
        CloudCredentials::Aws {
            access_key_id,
            secret_access_key,
            session_token,
            region,
            ..
        } => {
            assert_eq!(access_key_id, "ASIAXXXXXXXXXXX");
            assert_eq!(secret_access_key, "wJalrXUtnFEMI/K7MDENG");
            assert_eq!(session_token.as_deref(), Some("FwoGZXIvYXdzEBY"));
            assert_eq!(region, "us-west-2");
        }
        _ => panic!("expected Aws variant"),
    }
}

#[test]
fn parse_sts_response_missing_field() {
    let xml = "<Root><AccessKeyId>AKIA</AccessKeyId></Root>";

    assert!(matches!(
        parse_sts_response(xml, "us-east-1"),
        Err(AuthError::InvalidCredentialResponse(_))
    ));
}

#[test]
fn classify_sts_error_expired_token() {
    let xml = "<Error><Code>ExpiredTokenException</Code><Message>Token expired</Message></Error>";

    assert!(matches!(
        classify_sts_error(xml),
        AuthError::CredentialsExpired(_)
    ));
}

#[test]
fn classify_sts_error_access_denied() {
    let xml = "<Error><Code>AccessDenied</Code><Message>Not authorized</Message></Error>";

    assert!(matches!(
        classify_sts_error(xml),
        AuthError::AwsStsRejected(_)
    ));
}

#[test]
fn parse_iso8601_valid() {
    let ts = parse_iso8601("2026-04-24T18:00:00Z").unwrap();
    let epoch_secs = ts.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();

    assert_eq!(epoch_secs, 1777053600);
}

#[test]
fn parse_iso8601_invalid() {
    assert!(parse_iso8601("not-a-date").is_none());
    assert!(parse_iso8601("2026-04-24").is_none());
    assert!(parse_iso8601("").is_none());
}

#[test]
fn shellexpand_tilde_no_tilde() {
    assert_eq!(shellexpand_tilde("/absolute/path"), "/absolute/path");
}

#[test]
fn urlencoded_special_chars() {
    let encoded = urlencoded("arn:aws:iam::123:role/test");

    assert!(encoded.contains("%3A"));
}

#[test]
fn new_preserves_config_region() {
    let provider = AwsOidcProvider::new(config("ap-southeast-1")).unwrap();

    assert_eq!(provider.region, "ap-southeast-1");
}

#[test]
fn is_cached_valid_returns_false_for_none() {
    assert!(!AwsOidcProvider::is_cached_valid(None));
}

#[test]
fn is_cached_valid_returns_false_within_refresh_window() {
    let cached = Some(CachedAwsCreds {
        creds: CloudCredentials::Aws {
            access_key_id: "AK".into(),
            secret_access_key: "SK".into(),
            session_token: Some("ST".into()),
            expires_at: SystemTime::now() + Duration::from_secs(240),
            region: "us-east-1".into(),
        },
        expires_at: SystemTime::now() + Duration::from_secs(240),
    });

    assert!(!AwsOidcProvider::is_cached_valid(cached.as_ref()));
}

#[test]
fn is_cached_valid_returns_true_outside_refresh_window() {
    let cached = Some(CachedAwsCreds {
        creds: CloudCredentials::Aws {
            access_key_id: "AK".into(),
            secret_access_key: "SK".into(),
            session_token: Some("ST".into()),
            expires_at: SystemTime::now() + Duration::from_secs(1800),
            region: "us-east-1".into(),
        },
        expires_at: SystemTime::now() + Duration::from_secs(1800),
    });

    assert!(AwsOidcProvider::is_cached_valid(cached.as_ref()));
}
