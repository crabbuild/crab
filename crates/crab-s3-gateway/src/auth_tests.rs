use super::*;

const TOKEN: &str = "session-token-qualification-value";

fn credential(expires_at: Option<time::OffsetDateTime>) -> Credential {
    Credential {
        secret: SecretKey::from("qualification-secret"),
        session: expires_at.map(|expires_at| SessionCredential {
            token: SecretKey::from(TOKEN),
            expires_at,
        }),
        principal: "principal".to_owned(),
    }
}

fn signed_headers(token: Option<&str>, signs_token: bool) -> HeaderMap {
    let mut headers = HeaderMap::new();
    let signed_headers = if signs_token {
        "host;x-amz-date;x-amz-security-token"
    } else {
        "host;x-amz-date"
    };
    headers.insert(
        header::AUTHORIZATION,
        format!(
            "AWS4-HMAC-SHA256 Credential=key/scope, SignedHeaders={signed_headers}, Signature=value"
        )
        .parse()
        .unwrap(),
    );
    if let Some(token) = token {
        headers.insert("x-amz-security-token", token.parse().unwrap());
    }
    headers
}

#[test]
fn static_credentials_reject_session_tokens() {
    let error = validate_session_credential(
        &credential(None),
        &signed_headers(Some(TOKEN), true),
        &"/bucket/key".parse().unwrap(),
        time::OffsetDateTime::now_utc(),
    )
    .unwrap_err();
    assert_eq!(error.code().as_str(), "InvalidToken");
}

#[test]
fn temporary_credentials_require_exact_signed_header_token() {
    let now = time::OffsetDateTime::now_utc();
    let credential = credential(Some(now + time::Duration::hours(1)));
    validate_session_credential(
        &credential,
        &signed_headers(Some(TOKEN), true),
        &"/bucket/key".parse().unwrap(),
        now,
    )
    .unwrap();
    for (token, signs_token, code) in [
        (None, true, "InvalidToken"),
        (Some("wrong-session-token"), true, "InvalidToken"),
        (Some(TOKEN), false, "SignatureDoesNotMatch"),
    ] {
        let error = validate_session_credential(
            &credential,
            &signed_headers(token, signs_token),
            &"/bucket/key".parse().unwrap(),
            now,
        )
        .unwrap_err();
        assert_eq!(error.code().as_str(), code);
    }
}

#[test]
fn temporary_credentials_accept_signed_query_token_and_expire() {
    let now = time::OffsetDateTime::now_utc();
    let active = credential(Some(now + time::Duration::hours(1)));
    let uri: Uri = format!("/bucket/key?X-Amz-Signature=value&X-Amz-Security-Token={TOKEN}")
        .parse()
        .unwrap();
    validate_session_credential(&active, &HeaderMap::new(), &uri, now).unwrap();

    let expired = credential(Some(now));
    let error = validate_session_credential(&expired, &HeaderMap::new(), &uri, now).unwrap_err();
    assert_eq!(error.code().as_str(), "ExpiredToken");
}

#[test]
fn temporary_credentials_reject_ambiguous_token_sources() {
    let now = time::OffsetDateTime::now_utc();
    let credential = credential(Some(now + time::Duration::hours(1)));
    for (headers, uri) in [
        (
            signed_headers(Some(TOKEN), true),
            format!("/bucket/key?X-Amz-Signature=value&X-Amz-Security-Token={TOKEN}"),
        ),
        (
            HeaderMap::new(),
            format!(
                "/bucket/key?X-Amz-Signature=value&X-Amz-Security-Token={TOKEN}&X-Amz-Security-Token={TOKEN}"
            ),
        ),
    ] {
        let error = validate_session_credential(&credential, &headers, &uri.parse().unwrap(), now)
            .unwrap_err();
        assert_eq!(error.code().as_str(), "InvalidToken");
    }
}
