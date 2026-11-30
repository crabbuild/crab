use super::*;
use crate::tests::http::credential_authority::{Change, retire};
use axum::http::{HeaderMap, header};

#[tokio::test(flavor = "multi_thread")]
async fn connection_and_binding_reapproval_require_new_sigv4_keys_and_block_old_writes() {
    let h = Harness::with_ci_key("qualified-s3-listener").await;
    let s3 = serve(&h).await;
    for (index, change) in [Change::Connection, Change::Binding]
        .into_iter()
        .enumerate()
    {
        let cookie = h.login().await;
        let key = create_key(&h, &cookie, "write").await;
        let auth = h.server.auth.as_ref().unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(header::COOKIE, cookie.parse().unwrap());
        let principal = auth.principal(&headers).await.unwrap();
        let account = principal.account_id().unwrap();
        let object = format!(
            "{}/team/private/data/qualification-{index}.txt",
            s3.endpoint
        );
        let (status, body) =
            text(signed(&h, Method::PUT, &object, b"before retirement", &key)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        retire(
            &h.server,
            account,
            principal.identity_context().unwrap(),
            change,
        )
        .await;
        let (status, body) = text(signed(
            &h,
            Method::PUT,
            &object,
            b"forbidden replacement",
            &key,
        ))
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        assert!(body.contains("InvalidAccessKeyId"), "{body}");
        let fresh_cookie = h.login().await;
        let fresh_key = create_key(&h, &fresh_cookie, "write").await;
        let (status, body) = text(signed(&h, Method::GET, &object, b"", &fresh_key)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body, "before retirement");
        let (status, body) = text(signed(
            &h,
            Method::PUT,
            &object,
            b"newly authorized",
            &fresh_key,
        ))
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let (status, body) = text(signed(&h, Method::GET, &object, b"", &fresh_key)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body, "newly authorized");
        let (status, body) = text(signed(&h, Method::GET, &object, b"", &key)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        assert!(body.contains("InvalidAccessKeyId"), "{body}");
    }
    drop(s3);
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn native_credential_outage_preserves_its_source_and_returns_a_safe_service_error() {
    use crate::auth::AuthError;
    use crate::s3::{Keys, SharedKeys};
    use s3s::{S3ErrorCode, auth::S3Auth};
    use std::sync::{Arc, Mutex};

    let h = Harness::with_ci_key("s3-authority-outage").await;
    let cookie = h.login().await;
    let key = create_key(&h, &cookie, "read").await;
    let listener = serve(&h).await;
    let resolver = SharedKeys(Arc::new(Keys {
        server: h.server.clone(),
        verified: Mutex::default(),
    }));
    assert!(resolver.get_secret_key(&key.id).await.is_ok());
    h.server.cells().unwrap().close_admission();

    let error = resolver.get_secret_key(&key.id).await.unwrap_err();
    assert_eq!(error.code(), &S3ErrorCode::ServiceUnavailable);
    let source = error.source().unwrap();
    assert!(matches!(
        source.downcast_ref::<AuthError>(),
        Some(AuthError::NativeAuthority(_))
    ));
    let internal_message = source.to_string();
    assert_eq!(
        error.message(),
        Some("Access keys are temporarily unavailable")
    );
    assert!(resolver.0.verified.lock().unwrap().contains_key(&key.id));

    // The earlier signature handoff must not replace fresh credential checks,
    // and its native error must never become an invalid-key response or XML detail.
    let (status, body) = text(signed(
        &h,
        Method::GET,
        &format!("{}/team/private/data/outage.txt", listener.endpoint),
        b"",
        &key,
    ))
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert!(body.contains("<Code>ServiceUnavailable</Code>"), "{body}");
    assert!(
        body.contains("<Message>Access keys are temporarily unavailable</Message>"),
        "{body}"
    );
    assert!(!body.contains(&internal_message), "{body}");
    assert!(!body.contains("InvalidAccessKeyId"), "{body}");
    drop(listener);
    h.close().await;
}
