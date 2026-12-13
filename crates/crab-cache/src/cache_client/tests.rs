use super::*;
use std::net::SocketAddr;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::Response;
use axum::routing::get;
use tokio::net::TcpListener;

/// Helper: build a CacheClient with the given auth mode (no CA cert).
fn client_with_auth(auth: &CacheServiceAuth) -> CacheClient {
    CacheClient::new("http://localhost:9999", auth, None, None, None).unwrap()
}

#[tokio::test]
async fn http_client_is_built_by_the_first_request_and_shared_by_clones() {
    let client = client_with_auth(&CacheServiceAuth::None);
    let clone = client.clone();
    assert!(client.http.get().is_none());

    let built: *const Client = clone.http().await.unwrap();

    assert!(std::ptr::eq(built, client.http().await.unwrap()));
}

async fn start_range_server(
    status: StatusCode,
    content_range: Option<&'static str>,
    body: &'static [u8],
) -> (SocketAddr, tokio::sync::oneshot::Sender<()>) {
    let router = Router::new().route(
        "/v1/{*path}",
        get(move || async move {
            let mut response = Response::new(Body::from(body));
            *response.status_mut() = status;
            if let Some(value) = content_range {
                response
                    .headers_mut()
                    .insert(header::CONTENT_RANGE, HeaderValue::from_static(value));
            }
            response
        }),
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        axum::serve(listener, router)
            .with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            })
            .await
            .unwrap();
    });

    (addr, shutdown_tx)
}

async fn start_head_server(
    status: StatusCode,
    content_length: Option<&'static str>,
    cache_status: Option<&'static str>,
) -> (SocketAddr, tokio::sync::oneshot::Sender<()>) {
    let router = Router::new().route(
        "/v1/{*path}",
        get(|| async { StatusCode::METHOD_NOT_ALLOWED }).head(move || async move {
            let mut response = Response::new(Body::empty());
            *response.status_mut() = status;
            if let Some(value) = content_length {
                response
                    .headers_mut()
                    .insert(header::CONTENT_LENGTH, HeaderValue::from_static(value));
            }
            if let Some(value) = cache_status {
                response
                    .headers_mut()
                    .insert("x-cache", HeaderValue::from_static(value));
            }
            response
        }),
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        axum::serve(listener, router)
            .with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            })
            .await
            .unwrap();
    });

    (addr, shutdown_tx)
}

#[test]
fn apply_auth_none_adds_no_headers() {
    let client = client_with_auth(&CacheServiceAuth::None);
    assert!(client.auth_header.is_none());

    // Verify apply_auth doesn't panic and returns the builder unchanged.
    let req = Client::new().get("http://localhost:9999/v1/test");
    let req = client.apply_auth(req);
    let built = req.build().unwrap();
    // No auth-related headers should be present.
    assert!(built.headers().get("x-cache-psk").is_none());
    assert!(built.headers().get("authorization").is_none());
}

#[test]
fn apply_auth_psk_attaches_x_cache_psk_header() {
    let client = client_with_auth(&CacheServiceAuth::Psk("my-secret-key".to_string()));
    assert_eq!(
        client.auth_header,
        Some((
            HeaderName::from_static("x-cache-psk"),
            "my-secret-key".to_string()
        ))
    );

    let req = Client::new().get("http://localhost:9999/v1/test");
    let req = client.apply_auth(req);
    let built = req.build().unwrap();
    assert_eq!(
        built
            .headers()
            .get("x-cache-psk")
            .unwrap()
            .to_str()
            .unwrap(),
        "my-secret-key"
    );
}

#[test]
fn apply_auth_bearer_attaches_authorization_header() {
    let client = client_with_auth(&CacheServiceAuth::Bearer("tok-abc123".to_string()));
    assert_eq!(
        client.auth_header,
        Some((AUTHORIZATION, "Bearer tok-abc123".to_string()))
    );

    let req = Client::new().get("http://localhost:9999/v1/test");
    let req = client.apply_auth(req);
    let built = req.build().unwrap();
    assert_eq!(
        built
            .headers()
            .get("authorization")
            .unwrap()
            .to_str()
            .unwrap(),
        "Bearer tok-abc123"
    );
}

#[test]
fn apply_auth_mtls_adds_no_header() {
    let client = client_with_auth(&CacheServiceAuth::Mtls);
    assert!(client.auth_header.is_none());

    let req = Client::new().get("http://localhost:9999/v1/test");
    let built = client.apply_auth(req).build().unwrap();

    assert!(built.headers().get("x-cache-psk").is_none());
    assert!(built.headers().get("authorization").is_none());
}

#[test]
fn new_with_invalid_ca_cert_path_returns_error() {
    let result = CacheClient::new(
        "http://localhost:9999",
        &CacheServiceAuth::None,
        Some(Path::new("/nonexistent/ca.pem")),
        None,
        None,
    );
    assert!(result.is_err());
    let err = result.unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("failed to read CA cert"));
}

#[test]
fn new_with_invalid_pem_content_returns_error() {
    // Write a temp file with invalid PEM content.
    let dir = tempfile::tempdir().unwrap();
    let cert_path = dir.path().join("bad.pem");
    std::fs::write(&cert_path, b"not a valid PEM").unwrap();

    let result = CacheClient::new(
        "http://localhost:9999",
        &CacheServiceAuth::None,
        Some(&cert_path),
        None,
        None,
    );
    assert!(result.is_err());
    let err = result.unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("invalid PEM CA cert"));
}

#[test]
fn new_with_client_cert_without_key_returns_error() {
    let dir = tempfile::tempdir().unwrap();
    let cert_path = dir.path().join("client.pem");
    std::fs::write(&cert_path, b"not a valid client cert").unwrap();

    let result = CacheClient::new(
        "http://localhost:9999",
        &CacheServiceAuth::Mtls,
        None,
        Some(&cert_path),
        None,
    );

    assert!(result.unwrap_err().to_string().contains("client key"));
}

#[test]
fn new_with_invalid_client_identity_returns_error() {
    let dir = tempfile::tempdir().unwrap();
    let cert_path = dir.path().join("client.pem");
    let key_path = dir.path().join("client-key.pem");
    std::fs::write(&cert_path, b"not a valid client cert").unwrap();
    std::fs::write(&key_path, b"not a valid client key").unwrap();

    let result = CacheClient::new(
        "http://localhost:9999",
        &CacheServiceAuth::Mtls,
        None,
        Some(&cert_path),
        Some(&key_path),
    );

    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("invalid cache service client cert/key")
    );
}

#[test]
fn base_url_trailing_slash_is_stripped() {
    let client = client_with_auth(&CacheServiceAuth::None);
    assert_eq!(client.base_url, "http://localhost:9999");

    let client2 = CacheClient::new(
        "http://localhost:9999/",
        &CacheServiceAuth::None,
        None,
        None,
        None,
    )
    .unwrap();
    assert_eq!(client2.base_url, "http://localhost:9999");
}

#[tokio::test]
async fn get_accepts_ok_full_object_response() {
    let (addr, shutdown) = start_range_server(StatusCode::OK, None, b"full object").await;
    let client = CacheClient::new(
        &format!("http://{addr}"),
        &CacheServiceAuth::None,
        None,
        None,
        None,
    )
    .unwrap();

    let data = client.get("xorbs/test").await.unwrap();

    assert_eq!(data, Bytes::from_static(b"full object"));
    let _ = shutdown.send(());
}

#[cfg(feature = "remote-client")]
#[tokio::test]
async fn download_to_path_streams_full_object_without_buffering() {
    let (addr, shutdown) = start_range_server(StatusCode::OK, None, b"pack body").await;
    let client = CacheClient::new(
        &format!("http://{addr}"),
        &CacheServiceAuth::None,
        None,
        None,
        None,
    )
    .unwrap();
    let tempdir = tempfile::tempdir().unwrap();
    let dest = tempdir.path().join("pack.pack");

    let written = client
        .download_to_path("repo/packs/pack-test.pack", &dest)
        .await
        .unwrap();

    assert_eq!(written, Some(9));
    assert_eq!(tokio::fs::read(&dest).await.unwrap(), b"pack body");
    let _ = shutdown.send(());
}

#[tokio::test]
async fn get_stream_rejects_truncated_body() {
    use futures_util::StreamExt as _;

    let (addr, shutdown) = start_range_server(StatusCode::OK, None, b"short").await;
    let client = CacheClient::new(
        &format!("http://{addr}"),
        &CacheServiceAuth::None,
        None,
        None,
        None,
    )
    .unwrap();
    let mut response = client
        .get_stream("repo/packs/pack-test.pack")
        .await
        .unwrap()
        .unwrap();
    response.content_length = Some(12);
    let chunks: Vec<_> = response.into_stream().collect().await;

    assert!(chunks.iter().any(|chunk| chunk.is_err()));
    let _ = shutdown.send(());
}

#[cfg(feature = "remote-client")]
#[tokio::test]
async fn bounded_download_removes_partial_file_when_body_exceeds_limit() {
    let (addr, shutdown) = start_range_server(StatusCode::OK, None, b"too large").await;
    let client = CacheClient::new(
        &format!("http://{addr}"),
        &CacheServiceAuth::None,
        None,
        None,
        None,
    )
    .unwrap();
    let tempdir = tempfile::tempdir().unwrap();
    let dest = tempdir.path().join("pack.pack");

    let error = client
        .download_to_path_bounded("repo/packs/pack-test.pack", &dest, 3)
        .await
        .unwrap_err();

    assert!(error.to_string().contains("bounded download limit"));
    assert!(!dest.exists());
    let _ = shutdown.send(());
}

#[tokio::test]
async fn head_parses_content_length_and_cache_status() {
    let (addr, shutdown) = start_head_server(StatusCode::OK, Some("123"), Some("HIT")).await;
    let client = CacheClient::new(
        &format!("http://{addr}"),
        &CacheServiceAuth::None,
        None,
        None,
        None,
    )
    .unwrap();

    let head = client.head("xorbs/test").await.unwrap();

    assert_eq!(head.size, 123);
    assert_eq!(head.cache_status.as_deref(), Some("HIT"));
    let _ = shutdown.send(());
}

#[tokio::test]
async fn head_rejects_non_ok_status() {
    let (addr, shutdown) = start_head_server(StatusCode::NOT_FOUND, Some("0"), Some("MISS")).await;
    let client = CacheClient::new(
        &format!("http://{addr}"),
        &CacheServiceAuth::None,
        None,
        None,
        None,
    )
    .unwrap();

    let err = client.head("xorbs/test").await.unwrap_err();

    assert!(err.to_string().contains("expected HTTP 200"));
    let _ = shutdown.send(());
}

#[tokio::test]
async fn get_rejects_partial_content_for_full_object_response() {
    let (addr, shutdown) =
        start_range_server(StatusCode::PARTIAL_CONTENT, Some("bytes 0-3/10"), b"part").await;
    let client = CacheClient::new(
        &format!("http://{addr}"),
        &CacheServiceAuth::None,
        None,
        None,
        None,
    )
    .unwrap();

    let err = client.get("xorbs/test").await.unwrap_err();

    assert!(err.to_string().contains("expected HTTP 200"));
    let _ = shutdown.send(());
}

#[tokio::test]
async fn get_range_accepts_matching_partial_content() {
    let (addr, shutdown) =
        start_range_server(StatusCode::PARTIAL_CONTENT, Some("bytes 2-4/10"), b"234").await;
    let client = CacheClient::new(
        &format!("http://{addr}"),
        &CacheServiceAuth::None,
        None,
        None,
        None,
    )
    .unwrap();

    let data = client.get_range("xorbs/test", 2..5).await.unwrap();

    assert_eq!(data, Bytes::from_static(b"234"));
    let _ = shutdown.send(());
}

#[tokio::test]
async fn get_range_with_status_reports_content_range_metadata() {
    let (addr, shutdown) =
        start_range_server(StatusCode::PARTIAL_CONTENT, Some("bytes 2-4/10"), b"234").await;
    let client = CacheClient::new(
        &format!("http://{addr}"),
        &CacheServiceAuth::None,
        None,
        None,
        None,
    )
    .unwrap();

    let range = client
        .get_range_with_status("xorbs/test", 2..5)
        .await
        .unwrap();

    assert_eq!(range.data, Bytes::from_static(b"234"));
    assert_eq!(range.range, 2..5);
    assert_eq!(range.total_size, 10);
    let _ = shutdown.send(());
}

#[tokio::test]
async fn get_range_accepts_content_range_clipped_at_eof() {
    let (addr, shutdown) = start_range_server(
        StatusCode::PARTIAL_CONTENT,
        Some("bytes 2-9/10"),
        b"23456789",
    )
    .await;
    let client = CacheClient::new(
        &format!("http://{addr}"),
        &CacheServiceAuth::None,
        None,
        None,
        None,
    )
    .unwrap();

    let range = client
        .get_range_with_status("xorbs/test", 2..100)
        .await
        .unwrap();

    assert_eq!(range.data, Bytes::from_static(b"23456789"));
    assert_eq!(range.range, 2..10);
    assert_eq!(range.total_size, 10);
    let _ = shutdown.send(());
}

#[tokio::test]
async fn get_range_rejects_success_status_without_partial_content() {
    let (addr, shutdown) =
        start_range_server(StatusCode::OK, Some("bytes 2-4/10"), b"0123456789").await;
    let client = CacheClient::new(
        &format!("http://{addr}"),
        &CacheServiceAuth::None,
        None,
        None,
        None,
    )
    .unwrap();

    let err = client.get_range("xorbs/test", 2..5).await.unwrap_err();

    assert!(err.to_string().contains("expected HTTP 206"));
    let _ = shutdown.send(());
}

#[tokio::test]
async fn get_range_rejects_missing_content_range() {
    let (addr, shutdown) = start_range_server(StatusCode::PARTIAL_CONTENT, None, b"234").await;
    let client = CacheClient::new(
        &format!("http://{addr}"),
        &CacheServiceAuth::None,
        None,
        None,
        None,
    )
    .unwrap();

    let err = client.get_range("xorbs/test", 2..5).await.unwrap_err();

    assert!(err.to_string().contains("missing Content-Range"));
    let _ = shutdown.send(());
}

#[tokio::test]
async fn get_range_rejects_mismatched_content_range() {
    let (addr, shutdown) =
        start_range_server(StatusCode::PARTIAL_CONTENT, Some("bytes 0-2/10"), b"012").await;
    let client = CacheClient::new(
        &format!("http://{addr}"),
        &CacheServiceAuth::None,
        None,
        None,
        None,
    )
    .unwrap();

    let err = client.get_range("xorbs/test", 2..5).await.unwrap_err();

    assert!(err.to_string().contains("mismatched Content-Range"));
    let _ = shutdown.send(());
}

#[tokio::test]
async fn get_range_rejects_invalid_content_range_total() {
    let (addr, shutdown) = start_range_server(
        StatusCode::PARTIAL_CONTENT,
        Some("bytes 2-4/not-a-size"),
        b"234",
    )
    .await;
    let client = CacheClient::new(
        &format!("http://{addr}"),
        &CacheServiceAuth::None,
        None,
        None,
        None,
    )
    .unwrap();

    let err = client.get_range("xorbs/test", 2..5).await.unwrap_err();

    assert!(err.to_string().contains("invalid Content-Range"));
    let _ = shutdown.send(());
}

#[tokio::test]
async fn get_range_rejects_mismatched_body_length() {
    let (addr, shutdown) =
        start_range_server(StatusCode::PARTIAL_CONTENT, Some("bytes 2-4/10"), b"23").await;
    let client = CacheClient::new(
        &format!("http://{addr}"),
        &CacheServiceAuth::None,
        None,
        None,
        None,
    )
    .unwrap();

    let err = client.get_range("xorbs/test", 2..5).await.unwrap_err();

    assert!(err.to_string().contains("range body length"));
    let _ = shutdown.send(());
}

#[tokio::test]
async fn get_range_rejects_oversized_body_before_materializing() {
    let (addr, shutdown) = start_range_server(
        StatusCode::PARTIAL_CONTENT,
        Some("bytes 2-4/10"),
        b"23456789",
    )
    .await;
    let client = CacheClient::new(
        &format!("http://{addr}"),
        &CacheServiceAuth::None,
        None,
        None,
        None,
    )
    .unwrap();

    let err = client.get_range("xorbs/test", 2..5).await.unwrap_err();

    assert!(err.to_string().contains("exceeds 3 bytes"));
    let _ = shutdown.send(());
}

#[tokio::test]
async fn get_range_empty_half_open_range_returns_empty_without_http() {
    let client = CacheClient::new(
        "http://127.0.0.1:9",
        &CacheServiceAuth::None,
        None,
        None,
        None,
    )
    .unwrap();

    let data = client.get_range("xorbs/test", 7..7).await.unwrap();

    assert!(data.is_empty());
}
