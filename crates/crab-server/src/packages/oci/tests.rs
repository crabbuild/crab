use std::sync::Arc;

use axum::{
    Router,
    body::Body,
    extract::Request,
    http::{StatusCode, header},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tower::ServiceExt;
use uuid::Uuid;

use super::{
    manifest::{OCI_IMAGE_INDEX_MEDIA_TYPE, OCI_IMAGE_MANIFEST_MEDIA_TYPE, parse_manifest},
    path::{OciRoute, parse_v2_tail},
};
use crate::{
    cells::package_registry::{RegistryRecord, RegistryVisibility, tokens::TokenScope},
    packages::CreatedRegistryToken,
    server::http,
    tests::server::{close, fixture},
};

fn sha256_digest(bytes: &[u8]) -> String {
    format!(
        "sha256:{}",
        crate::packages::storage::hex_lower(&Sha256::digest(bytes))
    )
}

fn basic_auth(password: &str) -> String {
    format!("Basic {}", STANDARD.encode(format!("crab:{password}")))
}

fn write_tar_header(name: &str, size: u64) -> [u8; 512] {
    let mut header = [0_u8; 512];
    let name_bytes = name.as_bytes();
    header[..name_bytes.len()].copy_from_slice(name_bytes);
    header[100..108].copy_from_slice(b"0000644\0");
    header[108..116].copy_from_slice(b"0000000\0");
    header[116..124].copy_from_slice(b"0000000\0");
    let size_oct = format!("{size:011o}\0");
    header[124..136].copy_from_slice(size_oct.as_bytes());
    header[136..148].copy_from_slice(b"00000000000\0");
    header[148..156].copy_from_slice(b"        ");
    header[156] = b'0';
    let cksum: u32 = header.iter().map(|&b| u32::from(b)).sum();
    let cksum_oct = format!("{cksum:06o}\0 ");
    header[148..156].copy_from_slice(cksum_oct.as_bytes());
    header
}

fn build_tar_archive(filename: &str, payload: &[u8]) -> Vec<u8> {
    let mut tar_buf = Vec::new();
    tar_buf.extend_from_slice(&write_tar_header(filename, payload.len() as u64));
    tar_buf.extend_from_slice(payload);
    let pad = (512 - (payload.len() % 512)) % 512;
    tar_buf.extend(std::iter::repeat_n(0_u8, pad));
    tar_buf.extend(std::iter::repeat_n(0_u8, 1024));
    tar_buf
}

async fn json_body(response: axum::response::Response) -> Value {
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap()
}

async fn bytes_body(response: axum::response::Response) -> Vec<u8> {
    response
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .to_vec()
}

async fn create_test_registry(
    app: &Router,
    owner: &str,
    slug: &str,
    visibility: RegistryVisibility,
) -> RegistryRecord {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/owners/{owner}/package-registries"))
                .header("host", "localhost:8788")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "slug": slug,
                        "ecosystem": "oci",
                        "display_name": "Containers",
                        "description": "Test OCI registry",
                        "visibility": visibility,
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    serde_json::from_value(json_body(resp).await).unwrap()
}

async fn create_test_token(
    app: &Router,
    registry_id: Uuid,
    name: &str,
    scope: TokenScope,
) -> CreatedRegistryToken {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/package-registries/{registry_id}/tokens"))
                .header("host", "localhost:8788")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "name": name,
                        "scope": scope,
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    serde_json::from_value(json_body(resp).await).unwrap()
}

async fn exchange_bearer(app: &Router, secret: &str, scopes: &[&str]) -> String {
    let mut uri = String::from("/v2/token?service=localhost%3A8788");
    for scope in scopes {
        uri.push_str("&scope=");
        uri.push_str(&urlencoding::encode(scope));
    }
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(uri)
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, basic_auth(secret))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = json_body(resp).await;
    let issued_at = body["issued_at"].as_str().unwrap();
    assert!(
        time::OffsetDateTime::parse(issued_at, &time::format_description::well_known::Rfc3339,)
            .is_ok(),
        "issued_at must be RFC3339, got {issued_at}"
    );
    body["token"].as_str().unwrap().to_owned()
}

async fn push_blob_monolithic(app: &Router, bearer: &str, repo: &str, bytes: &[u8]) -> String {
    let digest = sha256_digest(bytes);
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/v2/{repo}/blobs/uploads/?digest={digest}"))
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
                .body(Body::from(bytes.to_vec()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    assert_eq!(resp.headers()["docker-content-digest"], digest.as_str());
    digest
}

#[test]
fn oci_path_parser_handles_nested_images_and_rejects_traversal() {
    let route = parse_v2_tail("acme/containers/team/backend/api/manifests/v1.0.0").unwrap();
    assert!(matches!(
        route,
        OciRoute::Manifest { ref repo, ref reference }
        if repo.owner == "acme"
            && repo.registry == "containers"
            && repo.image == "team/backend/api"
            && reference == "v1.0.0"
    ));

    let init = parse_v2_tail("acme/containers/app/blobs/uploads/").unwrap();
    assert!(matches!(init, OciRoute::UploadInitiate { .. }));

    let init_no_slash = parse_v2_tail("acme/containers/app/blobs/uploads").unwrap();
    assert!(matches!(init_no_slash, OciRoute::UploadInitiate { .. }));

    let id = Uuid::now_v7();
    let sess = parse_v2_tail(&format!("acme/containers/app/blobs/uploads/{id}")).unwrap();
    assert!(matches!(sess, OciRoute::UploadSession { upload_id, .. } if upload_id == id));

    let digest = format!("sha256:{}", "a".repeat(64));
    assert!(matches!(
        parse_v2_tail(&format!("acme/containers/app/blobs/{digest}")).unwrap(),
        OciRoute::Blob { .. }
    ));
    assert!(matches!(
        parse_v2_tail("acme/containers/app/tags/list").unwrap(),
        OciRoute::TagsList { .. }
    ));
    assert!(matches!(
        parse_v2_tail(&format!("acme/containers/app/referrers/{digest}")).unwrap(),
        OciRoute::Referrers { .. }
    ));

    assert!(parse_v2_tail("acme/containers/../etc/manifests/v1").is_err());
    assert!(parse_v2_tail("acme/app/manifests/v1").is_err());
    assert!(parse_v2_tail("acme/containers/UPPER/manifests/v1").is_err());
    assert!(parse_v2_tail("acme/containers/app/blobs/sha256:short").is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pause_blocks_existing_oci_push_grants_without_interrupting_pulls() {
    let server = fixture().await;
    let app = http::router(Arc::clone(&server));
    let reg = create_test_registry(&app, "acme", "hub", RegistryVisibility::Private).await;
    let writer = create_test_token(&app, reg.id, "publisher", TokenScope::Write).await;
    let repo = "acme/hub/app";
    let jwt = exchange_bearer(&app, &writer.secret, &["repository:acme/hub/app:pull,push"]).await;
    let digest = push_blob_monolithic(&app, &jwt, repo, b"before").await;
    let paused = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PATCH")
                .uri(format!("/api/package-registries/{}", reg.id))
                .header("host", "localhost:8788")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"expected_policy_revision":reg.policy_revision,"writes_paused":true})
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(paused.status(), StatusCode::OK);
    let request = |method: &str, path: &str| {
        app.clone().oneshot(
            Request::builder()
                .method(method)
                .uri(format!("/v2/{repo}/{path}"))
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, format!("Bearer {jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
    };
    let denied = request("POST", "blobs/uploads/").await.unwrap();
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    let pull = request("GET", &format!("blobs/{digest}")).await.unwrap();
    assert_eq!(bytes_body(pull).await, b"before");
    close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn unresolved_manifest_reference_is_missing_for_reads_and_invalid_for_mutations() {
    let server = fixture().await;
    let app = http::router(server.clone());
    for (method, expected) in [
        ("GET", StatusCode::NOT_FOUND),
        ("HEAD", StatusCode::NOT_FOUND),
        ("PUT", StatusCode::BAD_REQUEST),
        ("DELETE", StatusCode::BAD_REQUEST),
    ] {
        let request = Request::builder()
            .method(method)
            .uri("/v2/acme/containers/app/manifests/.invalid")
            .header("host", "localhost:8788")
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            app.clone().oneshot(request).await.unwrap().status(),
            expected,
            "{method}"
        );
    }
    close(&server).await;
}

#[test]
fn oci_manifest_parser_extracts_edges_platforms_and_subject() {
    let config_digest = format!("sha256:{}", "1".repeat(64));
    let layer_digest = format!("sha256:{}", "2".repeat(64));
    let subject_digest = format!("sha256:{}", "3".repeat(64));
    let raw = json!({
        "schemaVersion": 2,
        "mediaType": OCI_IMAGE_MANIFEST_MEDIA_TYPE,
        "artifactType": "application/vnd.example.sbom+json",
        "config": {
            "mediaType": "application/vnd.oci.empty.v1+json",
            "digest": config_digest,
            "size": 2
        },
        "layers": [{
            "mediaType": "application/json",
            "digest": layer_digest,
            "size": 128
        }],
        "subject": {
            "mediaType": OCI_IMAGE_MANIFEST_MEDIA_TYPE,
            "digest": subject_digest,
            "size": 512
        },
        "annotations": {
            "org.opencontainers.artifact.description": "SBOM"
        }
    })
    .to_string();
    let parsed = parse_manifest(raw.as_bytes(), None).unwrap();
    assert_eq!(parsed.media_type, OCI_IMAGE_MANIFEST_MEDIA_TYPE);
    assert_eq!(
        parsed.artifact_type.as_deref(),
        Some("application/vnd.example.sbom+json")
    );
    assert_eq!(
        parsed.subject_digest.as_deref(),
        Some(subject_digest.as_str())
    );
    assert_eq!(parsed.edges.len(), 2);

    let index_raw = json!({
        "schemaVersion": 2,
        "mediaType": OCI_IMAGE_INDEX_MEDIA_TYPE,
        "manifests": [{
            "mediaType": OCI_IMAGE_MANIFEST_MEDIA_TYPE,
            "digest": subject_digest,
            "size": 512,
            "platform": { "architecture": "amd64", "os": "linux" }
        }]
    })
    .to_string();
    let parsed_index = parse_manifest(index_raw.as_bytes(), None).unwrap();
    assert_eq!(parsed_index.edges.len(), 1);
    assert!(parsed_index.edges[0].platform_json.is_some());
}

#[tokio::test(flavor = "multi_thread")]
async fn registry_lifecycle_and_oci_token_auth_push_pull_and_revocation() {
    let server = fixture().await;
    let app = http::router(Arc::clone(&server));

    // Idempotent creation with same request_id; conflict with different request_id.
    let req_id = Uuid::now_v7();
    let create_req = |request_id: Uuid| {
        Request::builder()
            .method("POST")
            .uri("/api/owners/acme/package-registries")
            .header("host", "localhost:8788")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "request_id": request_id,
                    "slug": "containers",
                    "ecosystem": "oci",
                    "display_name": "Acme Containers",
                    "visibility": "private"
                })
                .to_string(),
            ))
            .unwrap()
    };
    let first = app.clone().oneshot(create_req(req_id)).await.unwrap();
    assert_eq!(first.status(), StatusCode::CREATED);
    let registry: RegistryRecord = serde_json::from_value(json_body(first).await).unwrap();

    let replay = app.clone().oneshot(create_req(req_id)).await.unwrap();
    assert_eq!(replay.status(), StatusCode::CREATED);
    let replay_reg: RegistryRecord = serde_json::from_value(json_body(replay).await).unwrap();
    assert_eq!(replay_reg.id, registry.id);

    let conflict = app
        .clone()
        .oneshot(create_req(Uuid::now_v7()))
        .await
        .unwrap();
    assert_eq!(conflict.status(), StatusCode::CONFLICT);

    let write_tok = create_test_token(&app, registry.id, "ci-write", TokenScope::Write).await;
    let read_tok = create_test_token(&app, registry.id, "ci-read", TokenScope::Read).await;

    // Unauthenticated /v2/ emits Bearer challenge.
    let challenge = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v2/")
                .header("host", "localhost:8788")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(challenge.status(), StatusCode::UNAUTHORIZED);
    assert!(
        challenge.headers()[header::WWW_AUTHENTICATE]
            .to_str()
            .unwrap()
            .contains("/v2/token")
    );

    // Authenticated /v2/ succeeds.
    let v2_ok = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v2/")
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, basic_auth(&write_tok.secret))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(v2_ok.status(), StatusCode::OK);

    // Chunked resumable upload: POST -> PATCH (part 1) -> GET status -> PATCH (part 2) -> PUT.
    let write_jwt = exchange_bearer(
        &app,
        &write_tok.secret,
        &["repository:acme/containers/team/app:pull,push"],
    )
    .await;
    let layer_part1 = b"hello-oci-chunk-1-";
    let layer_part2 = b"hello-oci-chunk-2";
    let mut full_layer = Vec::new();
    full_layer.extend_from_slice(layer_part1);
    full_layer.extend_from_slice(layer_part2);
    let layer_digest = sha256_digest(&full_layer);

    let init = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v2/acme/containers/team/app/blobs/uploads/")
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, format!("Bearer {write_jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(init.status(), StatusCode::ACCEPTED);
    let upload_loc = init.headers()[header::LOCATION]
        .to_str()
        .unwrap()
        .to_owned();

    let patch1 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PATCH")
                .uri(&upload_loc)
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, format!("Bearer {write_jwt}"))
                .header(
                    header::CONTENT_RANGE,
                    format!("0-{}", layer_part1.len() - 1),
                )
                .body(Body::from(layer_part1.to_vec()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(patch1.status(), StatusCode::ACCEPTED);
    assert_eq!(
        patch1.headers()[header::RANGE],
        format!("0-{}", layer_part1.len() - 1).as_str()
    );

    // Status probe recovers committed offset; wrong Content-Range yields 416.
    let status_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(&upload_loc)
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, format!("Bearer {write_jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(status_resp.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        status_resp.headers()[header::RANGE],
        format!("0-{}", layer_part1.len() - 1).as_str()
    );

    let bad_offset = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PATCH")
                .uri(&upload_loc)
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, format!("Bearer {write_jwt}"))
                .header(header::CONTENT_RANGE, "0-5")
                .body(Body::from(b"bad".to_vec()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_offset.status(), StatusCode::RANGE_NOT_SATISFIABLE);

    let patch2 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PATCH")
                .uri(&upload_loc)
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, format!("Bearer {write_jwt}"))
                .header(
                    header::CONTENT_RANGE,
                    format!("{}-{}", layer_part1.len(), full_layer.len() - 1),
                )
                .body(Body::from(layer_part2.to_vec()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(patch2.status(), StatusCode::ACCEPTED);

    let put_done = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(format!("{upload_loc}?digest={layer_digest}"))
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, format!("Bearer {write_jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(put_done.status(), StatusCode::CREATED);

    let config_bytes = br#"{"architecture":"amd64","os":"linux"}"#;
    let config_digest =
        push_blob_monolithic(&app, &write_jwt, "acme/containers/team/app", config_bytes).await;

    let manifest_bytes = json!({
        "schemaVersion": 2,
        "mediaType": OCI_IMAGE_MANIFEST_MEDIA_TYPE,
        "config": {
            "mediaType": "application/vnd.oci.image.config.v1+json",
            "digest": config_digest,
            "size": config_bytes.len()
        },
        "layers": [{
            "mediaType": "application/vnd.oci.image.layer.v1.tar",
            "digest": layer_digest,
            "size": full_layer.len()
        }]
    })
    .to_string()
    .into_bytes();
    let manifest_digest = sha256_digest(&manifest_bytes);

    let put_manifest = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/v2/acme/containers/team/app/manifests/v1")
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, format!("Bearer {write_jwt}"))
                .header(header::CONTENT_TYPE, OCI_IMAGE_MANIFEST_MEDIA_TYPE)
                .body(Body::from(manifest_bytes.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(put_manifest.status(), StatusCode::CREATED);
    assert_eq!(
        put_manifest.headers()["docker-content-digest"],
        manifest_digest.as_str()
    );

    // Read-only token can pull, cannot push, and revocation invalidates even an active Bearer JWT immediately.
    let read_jwt = exchange_bearer(
        &app,
        &read_tok.secret,
        &["repository:acme/containers/team/app:pull"],
    )
    .await;

    let pull_manifest = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/v2/acme/containers/team/app/manifests/v1")
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, format!("Bearer {read_jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(pull_manifest.status(), StatusCode::OK);
    assert_eq!(bytes_body(pull_manifest).await, manifest_bytes);

    let pull_blob = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/v2/acme/containers/team/app/blobs/{layer_digest}"))
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, format!("Bearer {read_jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(pull_blob.status(), StatusCode::OK);
    assert_eq!(bytes_body(pull_blob).await, full_layer);

    let denied_push = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v2/acme/containers/team/app/blobs/uploads/")
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, basic_auth(&read_tok.secret))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(denied_push.status(), StatusCode::FORBIDDEN);

    let anon_denied = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/v2/acme/containers/team/app/manifests/v1")
                .header("host", "localhost:8788")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(anon_denied.status(), StatusCode::UNAUTHORIZED);

    // Revoke read token and verify existing JWT is rejected immediately.
    let revoke = app
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!(
                    "/api/package-registries/{}/tokens/{}",
                    registry.id, read_tok.summary.token_id
                ))
                .header("host", "localhost:8788")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(revoke.status(), StatusCode::NO_CONTENT);

    let after_revoke = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/v2/acme/containers/team/app/manifests/v1")
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, format!("Bearer {read_jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(after_revoke.status(), StatusCode::UNAUTHORIZED);

    // Switch registry to public visibility and verify anonymous pull succeeds.
    let stale_patch = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PATCH")
                .uri(format!("/api/package-registries/{}", registry.id))
                .header("host", "localhost:8788")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "expected_policy_revision": 99,
                        "visibility": "public"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(stale_patch.status(), StatusCode::CONFLICT);

    let public_patch = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PATCH")
                .uri(format!("/api/package-registries/{}", registry.id))
                .header("host", "localhost:8788")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "expected_policy_revision": registry.policy_revision,
                        "visibility": "public"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(public_patch.status(), StatusCode::OK);

    let anon_public = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/v2/acme/containers/team/app/manifests/v1")
                .header("host", "localhost:8788")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(anon_public.status(), StatusCode::OK);

    close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn oci_oauth2_post_token_and_scope_upgrade_challenge() {
    let server = fixture().await;
    let app = http::router(Arc::clone(&server));

    let registry =
        create_test_registry(&app, "acme", "containers", RegistryVisibility::Private).await;
    let write_tok = create_test_token(&app, registry.id, "push", TokenScope::Write).await;
    let read_tok = create_test_token(&app, registry.id, "pull", TokenScope::Read).await;

    // 1. OAuth2 POST /v2/token with grant_type=password & invalid password fails with 401.
    let bad_post = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v2/token")
                .header("host", "localhost:8788")
                .header("content-type", "application/x-www-form-urlencoded")
                .body(Body::from(
                    "grant_type=password&service=localhost%3A8788&client_id=docker&username=crab&password=wrong-secret",
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_post.status(), StatusCode::UNAUTHORIZED);

    // 2. OAuth2 POST /v2/token with valid write token & space-separated scopes returns 200 JWT.
    let scope_value =
        "repository:acme/containers/team/app:pull repository:acme/containers/team/app:push";
    let form_body = format!(
        "grant_type=password&service=localhost%3A8788&client_id=docker&access_type=offline&username=crab&password={}&scope={}",
        urlencoding::encode(&write_tok.secret),
        urlencoding::encode(scope_value),
    );
    let ok_post = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v2/token")
                .header("host", "localhost:8788")
                .header("content-type", "application/x-www-form-urlencoded")
                .body(Body::from(form_body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ok_post.status(), StatusCode::OK);
    let post_json = json_body(ok_post).await;
    let post_jwt = post_json["token"].as_str().unwrap().to_owned();
    let digest = push_blob_monolithic(&app, &post_jwt, "acme/containers/team/app", b"hello").await;
    let get_blob = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/v2/acme/containers/team/app/blobs/{digest}"))
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, format!("Bearer {post_jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(get_blob.status(), StatusCode::OK);

    // 3. Cached write-token JWT lacking push scope gets 401 + WWW-Authenticate scope upgrade challenge.
    let pull_only_write_jwt = exchange_bearer(
        &app,
        &write_tok.secret,
        &["repository:acme/containers/team/app:pull"],
    )
    .await;
    let upgrade_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v2/acme/containers/team/app/blobs/uploads/")
                .header("host", "localhost:8788")
                .header(
                    header::AUTHORIZATION,
                    format!("Bearer {pull_only_write_jwt}"),
                )
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(upgrade_resp.status(), StatusCode::UNAUTHORIZED);
    let challenge = upgrade_resp.headers()[header::WWW_AUTHENTICATE]
        .to_str()
        .unwrap();
    assert!(
        challenge.contains("scope=\"repository:acme/containers/team/app:pull,push\""),
        "expected push scope upgrade challenge, got {challenge}"
    );

    // 4. Read-only token JWT still gets 403 Forbidden (not a scope retry loop).
    let read_jwt = exchange_bearer(
        &app,
        &read_tok.secret,
        &["repository:acme/containers/team/app:pull"],
    )
    .await;
    let denied = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v2/acme/containers/team/app/blobs/uploads/")
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, format!("Bearer {read_jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);

    close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn oci_mount_index_referrers_range_tags_rollback_and_delete_restore() {
    let server = fixture().await;
    let app = http::router(Arc::clone(&server));

    let registry = create_test_registry(&app, "acme", "hub", RegistryVisibility::Private).await;
    let write_tok = create_test_token(&app, registry.id, "push", TokenScope::Write).await;
    let jwt = exchange_bearer(
        &app,
        &write_tok.secret,
        &[
            "repository:acme/hub/app-a:pull,push,delete",
            "repository:acme/hub/app-b:pull,push",
        ],
    )
    .await;

    let layer_bytes = b"0123456789abcdef";
    let layer_digest = push_blob_monolithic(&app, &jwt, "acme/hub/app-a", layer_bytes).await;
    let cfg_a = br#"{"architecture":"amd64","os":"linux"}"#;
    let cfg_a_digest = push_blob_monolithic(&app, &jwt, "acme/hub/app-a", cfg_a).await;
    let cfg_b = br#"{"architecture":"arm64","os":"linux"}"#;
    let cfg_b_digest = push_blob_monolithic(&app, &jwt, "acme/hub/app-a", cfg_b).await;

    // Push manifest v1 and v2 on app-a, with tags a, b, c, latest for pagination testing.
    let m1 = json!({
        "schemaVersion": 2,
        "mediaType": OCI_IMAGE_MANIFEST_MEDIA_TYPE,
        "config": { "mediaType": "application/vnd.oci.image.config.v1+json", "digest": cfg_a_digest, "size": cfg_a.len() },
        "layers": [{ "mediaType": "application/vnd.oci.image.layer.v1.tar", "digest": layer_digest, "size": layer_bytes.len() }]
    })
    .to_string()
    .into_bytes();
    let m1_digest = sha256_digest(&m1);

    let m2 = json!({
        "schemaVersion": 2,
        "mediaType": OCI_IMAGE_MANIFEST_MEDIA_TYPE,
        "config": { "mediaType": "application/vnd.oci.image.config.v1+json", "digest": cfg_b_digest, "size": cfg_b.len() },
        "layers": [{ "mediaType": "application/vnd.oci.image.layer.v1.tar", "digest": layer_digest, "size": layer_bytes.len() }]
    })
    .to_string()
    .into_bytes();
    let m2_digest = sha256_digest(&m2);

    for (tag, bytes) in [("a", &m1), ("b", &m1), ("c", &m1), ("latest", &m2)] {
        let put = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri(format!("/v2/acme/hub/app-a/manifests/{tag}"))
                    .header("host", "localhost:8788")
                    .header(header::AUTHORIZATION, format!("Bearer {jwt}"))
                    .header(header::CONTENT_TYPE, OCI_IMAGE_MANIFEST_MEDIA_TYPE)
                    .body(Body::from(bytes.clone()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(put.status(), StatusCode::CREATED);
    }

    // Multi-platform OCI Index referencing m1 and m2.
    let index_bytes = json!({
        "schemaVersion": 2,
        "mediaType": OCI_IMAGE_INDEX_MEDIA_TYPE,
        "manifests": [
            { "mediaType": OCI_IMAGE_MANIFEST_MEDIA_TYPE, "digest": m1_digest, "size": m1.len(), "platform": { "architecture": "amd64", "os": "linux" } },
            { "mediaType": OCI_IMAGE_MANIFEST_MEDIA_TYPE, "digest": m2_digest, "size": m2.len(), "platform": { "architecture": "arm64", "os": "linux" } }
        ]
    })
    .to_string()
    .into_bytes();
    let index_digest = sha256_digest(&index_bytes);
    let put_index = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/v2/acme/hub/app-a/manifests/multi")
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, format!("Bearer {jwt}"))
                .header(header::CONTENT_TYPE, OCI_IMAGE_INDEX_MEDIA_TYPE)
                .body(Body::from(index_bytes.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(put_index.status(), StatusCode::CREATED);

    // Push referrer artifact attached to index_digest.
    let empty_cfg = b"{}";
    let empty_cfg_digest = push_blob_monolithic(&app, &jwt, "acme/hub/app-a", empty_cfg).await;
    let sbom_layer = br#"{"spdxVersion":"SPDX-2.3"}"#;
    let sbom_digest = push_blob_monolithic(&app, &jwt, "acme/hub/app-a", sbom_layer).await;
    let referrer_bytes = json!({
        "schemaVersion": 2,
        "mediaType": OCI_IMAGE_MANIFEST_MEDIA_TYPE,
        "artifactType": "application/spdx+json",
        "config": { "mediaType": "application/vnd.oci.empty.v1+json", "digest": empty_cfg_digest, "size": empty_cfg.len() },
        "layers": [{ "mediaType": "application/spdx+json", "digest": sbom_digest, "size": sbom_layer.len() }],
        "subject": { "mediaType": OCI_IMAGE_INDEX_MEDIA_TYPE, "digest": index_digest, "size": index_bytes.len() }
    })
    .to_string()
    .into_bytes();
    let put_ref = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(format!(
                    "/v2/acme/hub/app-a/manifests/{}",
                    sha256_digest(&referrer_bytes)
                ))
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, format!("Bearer {jwt}"))
                .header(header::CONTENT_TYPE, OCI_IMAGE_MANIFEST_MEDIA_TYPE)
                .body(Body::from(referrer_bytes))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(put_ref.status(), StatusCode::CREATED);

    let refs = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!(
                    "/v2/acme/hub/app-a/referrers/{index_digest}?artifactType=application%2Fspdx%2Bjson"
                ))
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, format!("Bearer {jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(refs.status(), StatusCode::OK);
    assert_eq!(refs.headers()["oci-filters-applied"], "artifactType");
    let refs_json = json_body(refs).await;
    assert_eq!(refs_json["manifests"].as_array().unwrap().len(), 1);

    // Cross-repo blob isolation before mount + mount into app-b.
    let unmounted = app
        .clone()
        .oneshot(
            Request::builder()
                .method("HEAD")
                .uri(format!("/v2/acme/hub/app-b/blobs/{layer_digest}"))
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, format!("Bearer {jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unmounted.status(), StatusCode::NOT_FOUND);

    let mounted = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/v2/acme/hub/app-b/blobs/uploads/?mount={layer_digest}&from=acme/hub/app-a"
                ))
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, format!("Bearer {jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(mounted.status(), StatusCode::CREATED);

    // Blob range read 206 and 416.
    let range_ok = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/v2/acme/hub/app-b/blobs/{layer_digest}"))
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, format!("Bearer {jwt}"))
                .header(header::RANGE, "bytes=2-5")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(range_ok.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(range_ok.headers()[header::CONTENT_RANGE], "bytes 2-5/16");
    assert_eq!(bytes_body(range_ok).await, b"2345");

    let range_bad = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/v2/acme/hub/app-b/blobs/{layer_digest}"))
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, format!("Bearer {jwt}"))
                .header(header::RANGE, "bytes=999-1000")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(range_bad.status(), StatusCode::RANGE_NOT_SATISFIABLE);

    // Paginated /tags/list.
    let page1 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/v2/acme/hub/app-a/tags/list?n=2")
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, format!("Bearer {jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(page1.status(), StatusCode::OK);
    assert!(page1.headers().contains_key(header::LINK));
    let p1_json = json_body(page1).await;
    assert_eq!(p1_json["tags"], json!(["a", "b"]));

    // CAS tag rollback via Management API.
    let bad_cas = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(format!("/api/package-registries/{}/aliases", registry.id))
                .header("host", "localhost:8788")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "image": "app-a",
                        "tag": "latest",
                        "target_digest": m1_digest,
                        "expected_revision": 42
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_cas.status(), StatusCode::CONFLICT);

    let rollback = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(format!("/api/package-registries/{}/aliases", registry.id))
                .header("host", "localhost:8788")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "image": "app-a",
                        "tag": "latest",
                        "target_digest": m1_digest,
                        "expected_revision": 1
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(rollback.status(), StatusCode::OK);

    let head_latest = app
        .clone()
        .oneshot(
            Request::builder()
                .method("HEAD")
                .uri("/v2/acme/hub/app-a/manifests/latest")
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, format!("Bearer {jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        head_latest.headers()["docker-content-digest"],
        m1_digest.as_str()
    );

    // Soft-delete m2 by digest then restore via Management API.
    let del_m2 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!(
                    "/api/package-registries/{}/versions/{m2_digest}?image=app-a",
                    registry.id
                ))
                .header("host", "localhost:8788")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(del_m2.status(), StatusCode::NO_CONTENT);

    let hidden_m2 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("HEAD")
                .uri(format!("/v2/acme/hub/app-a/manifests/{m2_digest}"))
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, format!("Bearer {jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(hidden_m2.status(), StatusCode::NOT_FOUND);

    let deleted = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/package-registries/{}/deleted", registry.id))
                .header("host", "localhost:8788")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let page = json_body(deleted).await;
    assert_eq!(page["items"][0]["package"], "app-a");
    assert_eq!(page["items"][0]["version"], m2_digest);

    let restore_m2 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/api/package-registries/{}/versions/{m2_digest}/restore?image=app-a",
                    registry.id
                ))
                .header("host", "localhost:8788")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(restore_m2.status(), StatusCode::OK);

    let restored_m2 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("HEAD")
                .uri(format!("/v2/acme/hub/app-a/manifests/{m2_digest}"))
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, format!("Bearer {jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(restored_m2.status(), StatusCode::OK);

    close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn oci_management_inspect_layers_config_xet_and_index() {
    let mut server = fixture().await;
    {
        let mutable = Arc::get_mut(&mut server).unwrap();
        let storage = mutable
            .package_storage
            .take()
            .unwrap()
            .with_xet_config(true, 4096);
        mutable.package_storage = Some(storage);
    }
    let app = http::router(Arc::clone(&server));

    let registry = create_test_registry(&app, "acme", "hub", RegistryVisibility::Private).await;
    let regs_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/owners/acme/package-registries")
                .header("host", "localhost:8788")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(regs_resp.status(), StatusCode::OK);
    let regs_json = json_body(regs_resp).await;
    assert_eq!(regs_json["items"].as_array().unwrap().len(), 1);
    assert_eq!(
        regs_json["registries"][0]["display_name"],
        registry.display_name
    );

    let write_tok = create_test_token(&app, registry.id, "ci", TokenScope::Write).await;
    let jwt = exchange_bearer(
        &app,
        &write_tok.secret,
        &["repository:acme/hub/app-multi:pull,push"],
    )
    .await;

    // 1. Push linux/amd64 image with one Xet-backed layer (>= 4096 B) + config + Dockerfile history.
    let mut xet_layer_bytes = Vec::with_capacity(4096);
    for i in 0..4096_u32 {
        xet_layer_bytes.push((i.wrapping_mul(31) ^ (i >> 3)) as u8);
    }
    let layer_amd64 = build_tar_archive("usr/bin/server", &xet_layer_bytes);
    let layer_amd64_digest =
        push_blob_monolithic(&app, &jwt, "acme/hub/app-multi", &layer_amd64).await;

    let cfg_amd64 = serde_json::to_vec(&json!({
        "architecture": "amd64",
        "os": "linux",
        "author": "Crab CI",
        "created": "2026-12-09T10:00:00Z",
        "config": {
            "Env": ["PATH=/usr/local/bin:/usr/bin", "APP_ENV=production"],
            "Entrypoint": ["/usr/bin/server"],
            "Cmd": ["--port=8080"],
            "WorkingDir": "/srv/app",
            "User": "1000:1000",
            "ExposedPorts": { "8080/tcp": {} },
            "Labels": { "org.opencontainers.image.source": "https://crab.build/acme/app" }
        },
        "rootfs": {
            "type": "layers",
            "diff_ids": [sha256_digest(&layer_amd64)]
        },
        "history": [
            {
                "created": "2026-12-09T09:59:00Z",
                "created_by": "COPY ./server /usr/bin/server",
                "comment": "install binary"
            },
            {
                "created": "2026-12-09T10:00:00Z",
                "created_by": "CMD [\"--port=8080\"]",
                "empty_layer": true
            }
        ]
    }))
    .unwrap();
    let cfg_amd64_digest = push_blob_monolithic(&app, &jwt, "acme/hub/app-multi", &cfg_amd64).await;

    let manifest_amd64_bytes = serde_json::to_vec(&json!({
        "schemaVersion": 2,
        "mediaType": OCI_IMAGE_MANIFEST_MEDIA_TYPE,
        "config": {
            "mediaType": "application/vnd.oci.image.config.v1+json",
            "digest": cfg_amd64_digest,
            "size": cfg_amd64.len()
        },
        "layers": [{
            "mediaType": "application/vnd.oci.image.layer.v1.tar",
            "digest": layer_amd64_digest,
            "size": layer_amd64.len()
        }]
    }))
    .unwrap();
    let manifest_amd64_digest = sha256_digest(&manifest_amd64_bytes);
    let put_amd64 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(format!(
                    "/v2/acme/hub/app-multi/manifests/{manifest_amd64_digest}"
                ))
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, format!("Bearer {jwt}"))
                .header(header::CONTENT_TYPE, OCI_IMAGE_MANIFEST_MEDIA_TYPE)
                .body(Body::from(manifest_amd64_bytes.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(put_amd64.status(), StatusCode::CREATED);

    // 2. Push linux/arm64 image manifest.
    let layer_arm64 = build_tar_archive("usr/bin/server-arm64", b"arm64-binary");
    let layer_arm64_digest =
        push_blob_monolithic(&app, &jwt, "acme/hub/app-multi", &layer_arm64).await;
    let cfg_arm64 = serde_json::to_vec(&json!({
        "architecture": "arm64",
        "os": "linux",
        "config": { "Cmd": ["/usr/bin/server-arm64"] },
        "rootfs": { "type": "layers", "diff_ids": [sha256_digest(&layer_arm64)] }
    }))
    .unwrap();
    let cfg_arm64_digest = push_blob_monolithic(&app, &jwt, "acme/hub/app-multi", &cfg_arm64).await;
    let manifest_arm64_bytes = serde_json::to_vec(&json!({
        "schemaVersion": 2,
        "mediaType": OCI_IMAGE_MANIFEST_MEDIA_TYPE,
        "config": {
            "mediaType": "application/vnd.oci.image.config.v1+json",
            "digest": cfg_arm64_digest,
            "size": cfg_arm64.len()
        },
        "layers": [{
            "mediaType": "application/vnd.oci.image.layer.v1.tar",
            "digest": layer_arm64_digest,
            "size": layer_arm64.len()
        }]
    }))
    .unwrap();
    let manifest_arm64_digest = sha256_digest(&manifest_arm64_bytes);
    let put_arm64 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(format!(
                    "/v2/acme/hub/app-multi/manifests/{manifest_arm64_digest}"
                ))
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, format!("Bearer {jwt}"))
                .header(header::CONTENT_TYPE, OCI_IMAGE_MANIFEST_MEDIA_TYPE)
                .body(Body::from(manifest_arm64_bytes.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(put_arm64.status(), StatusCode::CREATED);

    // 3. Push multi-arch index tagged :latest + SPDX referrer.
    let index_bytes = serde_json::to_vec(&json!({
        "schemaVersion": 2,
        "mediaType": OCI_IMAGE_INDEX_MEDIA_TYPE,
        "manifests": [
            {
                "mediaType": OCI_IMAGE_MANIFEST_MEDIA_TYPE,
                "digest": manifest_amd64_digest,
                "size": manifest_amd64_bytes.len(),
                "platform": { "os": "linux", "architecture": "amd64" }
            },
            {
                "mediaType": OCI_IMAGE_MANIFEST_MEDIA_TYPE,
                "digest": manifest_arm64_digest,
                "size": manifest_arm64_bytes.len(),
                "platform": { "os": "linux", "architecture": "arm64" }
            }
        ]
    }))
    .unwrap();
    let index_digest = sha256_digest(&index_bytes);
    let put_index = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/v2/acme/hub/app-multi/manifests/latest")
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, format!("Bearer {jwt}"))
                .header(header::CONTENT_TYPE, OCI_IMAGE_INDEX_MEDIA_TYPE)
                .body(Body::from(index_bytes.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(put_index.status(), StatusCode::CREATED);

    let empty_cfg = b"{}";
    let empty_cfg_digest = push_blob_monolithic(&app, &jwt, "acme/hub/app-multi", empty_cfg).await;
    let sbom_layer = br#"{"spdxVersion":"SPDX-2.3"}"#;
    let sbom_digest = push_blob_monolithic(&app, &jwt, "acme/hub/app-multi", sbom_layer).await;
    let ref_bytes = serde_json::to_vec(&json!({
        "schemaVersion": 2,
        "mediaType": OCI_IMAGE_MANIFEST_MEDIA_TYPE,
        "artifactType": "application/spdx+json",
        "config": {
            "mediaType": "application/vnd.oci.empty.v1+json",
            "digest": empty_cfg_digest,
            "size": empty_cfg.len()
        },
        "layers": [{
            "mediaType": "application/spdx+json",
            "digest": sbom_digest,
            "size": sbom_layer.len()
        }],
        "subject": {
            "mediaType": OCI_IMAGE_INDEX_MEDIA_TYPE,
            "digest": index_digest,
            "size": index_bytes.len()
        }
    }))
    .unwrap();
    let put_ref = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(format!(
                    "/v2/acme/hub/app-multi/manifests/{}",
                    sha256_digest(&ref_bytes)
                ))
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, format!("Bearer {jwt}"))
                .header(header::CONTENT_TYPE, OCI_IMAGE_MANIFEST_MEDIA_TYPE)
                .body(Body::from(ref_bytes))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(put_ref.status(), StatusCode::CREATED);

    // 4. Verify enriched images list endpoint.
    let images_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/api/package-registries/{}/images", registry.id))
                .header("host", "localhost:8788")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(images_resp.status(), StatusCode::OK);
    let images_json = json_body(images_resp).await;
    assert_eq!(
        (&images_json["total"], &images_json["summaries"][0]["image"]),
        (&json!(1), &json!("app-multi"))
    );
    assert_eq!(images_json["summaries"][0]["tag_count"], 1);
    assert_eq!(images_json["summaries"][0]["tags"][0]["tag"], "latest");
    assert_eq!(
        images_json["summaries"][0]["platforms"],
        json!(["linux/amd64", "linux/arm64"])
    );

    // 5. Inspect :latest index -> resolves default linux/amd64 target, Xet layer stats, config, referrers, and tag history.
    let inspect_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!(
                    "/api/package-registries/{}/inspect?image=app-multi&reference=latest",
                    registry.id
                ))
                .header("host", "localhost:8788")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(inspect_resp.status(), StatusCode::OK);
    let inspected = json_body(inspect_resp).await;
    assert_eq!(inspected["is_index"], true);
    assert_eq!(inspected["resolved_tag"], "latest");
    assert_eq!(inspected["platforms"].as_array().unwrap().len(), 2);
    assert_eq!(
        inspected["target_manifest"]["digest"],
        manifest_amd64_digest
    );
    assert_eq!(inspected["config"]["architecture"], "amd64");
    assert_eq!(inspected["config"]["working_dir"], "/srv/app");
    assert_eq!(
        inspected["config"]["labels"]["org.opencontainers.image.source"],
        "https://crab.build/acme/app"
    );
    assert_eq!(
        inspected["layers"][0]["created_by"],
        "COPY ./server /usr/bin/server"
    );
    assert_eq!(inspected["layers"][0]["storage_kind"], "xet");
    assert!(
        inspected["layers"][0]["xet_recipe"]["chunk_count"]
            .as_u64()
            .unwrap()
            >= 1
    );
    assert_eq!(inspected["referrers"].as_array().unwrap().len(), 1);
    assert_eq!(
        inspected["referrers"][0]["artifact_type"],
        "application/spdx+json"
    );
    assert_eq!(inspected["tag_history"][0]["tag"], "latest");

    // 6. Inspect arm64 child manifest directly by digest.
    let arm_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!(
                    "/api/package-registries/{}/inspect?image=app-multi&reference={manifest_arm64_digest}",
                    registry.id
                ))
                .header("host", "localhost:8788")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(arm_resp.status(), StatusCode::OK);
    let arm = json_body(arm_resp).await;
    assert_eq!(arm["is_index"], false);
    assert_eq!(arm["config"]["architecture"], "arm64");
    assert_eq!(arm["layers"][0]["storage_kind"], "whole");

    close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn idle_sweep_retries_unacknowledged_parts_and_preserves_active_uploads() {
    use crate::cells::{
        Address,
        package_registry::{ExpireUpload, uploads::ReapUploads},
    };
    let mut server = fixture().await;
    let requests = Arc::new(crate::tests::requests::Requests::default());
    let store = crab_storage::Store::new(requests.clone());
    Arc::get_mut(&mut server).unwrap().package_storage = Some(
        crate::packages::PackageStorageRoot::new(store.clone(), "test".into()),
    );
    let app = http::router(server.clone());
    let reg = create_test_registry(&app, "acme", "hub", RegistryVisibility::Private).await;
    let writer = create_test_token(&app, reg.id, "publisher", TokenScope::Write).await;
    let jwt = exchange_bearer(&app, &writer.secret, &["repository:acme/hub/app:pull,push"]).await;
    let request = |method: &str, path: &str, body: Body| {
        app.clone().oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, format!("Bearer {jwt}"))
                .body(body)
                .unwrap(),
        )
    };
    let start = || async {
        let init = request("POST", "/v2/acme/hub/app/blobs/uploads/", Body::empty())
            .await
            .unwrap();
        let location = init.headers()[header::LOCATION]
            .to_str()
            .unwrap()
            .to_owned();
        let id: Uuid = init.headers()["docker-upload-uuid"]
            .to_str()
            .unwrap()
            .parse()
            .unwrap();
        let response = request("PATCH", &location, Body::from("part"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        (id, location)
    };
    let (expired, _) = start().await;
    let (abandoned, _) = start().await;
    let (_, active) = start().await;
    let cells = crate::packages::cells(&server).unwrap();
    let address = Address::PackageRegistry(reg.id);
    let identity = || crate::app::mutation_identity().unwrap();
    cells
        .command::<ExpireUpload>(address, identity(), expired)
        .await
        .unwrap();
    // Lose the first worker after its transaction, before its DELETE.
    let pending = cells
        .command::<ReapUploads>(address, identity(), ())
        .await
        .unwrap()
        .output;
    assert_eq!(pending.len(), 1);
    cells
        .command::<ExpireUpload>(address, identity(), abandoned)
        .await
        .unwrap();
    requests.take();
    crate::packages::retention::sweep(&server).await.unwrap();
    let paths = requests.take();
    assert_eq!(
        paths
            .iter()
            .filter(|(method, _)| *method == "DELETE")
            .count(),
        2
    );
    assert!(!paths.iter().any(|(method, _)| *method == "LIST"));
    assert!(matches!(
        store
            .head(&object_store::path::Path::from(pending[0].clone()))
            .await,
        Err(crab_storage::StorageError::NotFound { .. })
    ));
    assert!(
        cells
            .command::<ReapUploads>(address, identity(), ())
            .await
            .unwrap()
            .output
            .is_empty()
    );
    // Both PATCH requests observe the same offset. Delay one body until
    // the other commit wins, then verify the loser cannot delete its part.
    let (ready, started) = tokio::sync::oneshot::channel();
    let (release, held) = tokio::sync::oneshot::channel();
    let delayed = Body::from_stream(futures_util::stream::once(async move {
        ready.send(()).unwrap();
        held.await.unwrap();
        Ok::<_, std::io::Error>(bytes::Bytes::from_static(b"late"))
    }));
    let first = async {
        started.await.unwrap();
        let reply = request("PATCH", &active, Body::from("winner"))
            .await
            .unwrap();
        release.send(()).unwrap();
        assert_eq!(reply.status(), StatusCode::ACCEPTED);
    };
    let (late, ()) = tokio::join!(request("PATCH", &active, delayed), first);
    assert_eq!(late.unwrap().status(), StatusCode::RANGE_NOT_SATISFIABLE);
    let finish = format!("{active}?digest={}", sha256_digest(b"partwinner"));
    assert_eq!(
        request("PUT", &finish, Body::empty())
            .await
            .unwrap()
            .status(),
        StatusCode::CREATED
    );
    close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn chunked_upload_resumes_after_cellar_restart() {
    let local = tempfile::tempdir().unwrap();
    let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let node_addr = listener.local_addr().unwrap();

    let node1 = crate::cells::runtime::test_node(local.path(), node_addr).await;
    let mut server1 = crate::tests::server::fixture_with_store(store.clone()).await;
    Arc::get_mut(&mut server1).unwrap().cells = Some(node1.client.clone());
    let app1 = http::router(Arc::clone(&server1));

    let registry =
        create_test_registry(&app1, "acme", "resumable", RegistryVisibility::Private).await;
    let write_tok = create_test_token(&app1, registry.id, "ci", TokenScope::Write).await;
    let jwt1 = exchange_bearer(
        &app1,
        &write_tok.secret,
        &["repository:acme/resumable/big:pull,push"],
    )
    .await;

    // Cross the multipart and Xet thresholds before interrupting the client.
    let mut first = vec![0; 17 * 1024 * 1024];
    fill_prng_bytes(&mut first, 42);
    let part1 = first.as_slice();
    let part2 = b"second-part-after-restart";
    let mut full = Vec::new();
    full.extend_from_slice(part1);
    full.extend_from_slice(part2);
    let full_digest = sha256_digest(&full);

    let init = app1
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v2/acme/resumable/big/blobs/uploads/")
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, format!("Bearer {jwt1}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(init.status(), StatusCode::ACCEPTED);
    let upload_loc = init.headers()[header::LOCATION]
        .to_str()
        .unwrap()
        .to_owned();

    let patch1 = app1
        .clone()
        .oneshot(
            Request::builder()
                .method("PATCH")
                .uri(&upload_loc)
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, format!("Bearer {jwt1}"))
                .header(header::CONTENT_RANGE, format!("0-{}", part1.len() - 1))
                .body(Body::from(part1.to_vec()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(patch1.status(), StatusCode::ACCEPTED);

    // Shut down node1 cleanly, preserving Cellar state on disk, while keeping the shared object store.
    close(&server1).await;
    crate::cells::runtime::finish_shutdown(
        node1
            .node
            .shutdown(cellule::sdk::ShutdownMode::Preserve)
            .await
            .unwrap(),
    )
    .unwrap();

    // Start a fresh Cellar node and server on the same data directory and object store.
    let node2 = crate::cells::runtime::test_node(local.path(), node_addr).await;
    let mut server2 = crate::tests::server::fixture_with_store(store).await;
    Arc::get_mut(&mut server2).unwrap().cells = Some(node2.client.clone());
    let app2 = http::router(Arc::clone(&server2));

    let jwt2 = exchange_bearer(
        &app2,
        &write_tok.secret,
        &["repository:acme/resumable/big:pull,push"],
    )
    .await;

    let status_after_restart = app2
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(&upload_loc)
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, format!("Bearer {jwt2}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(status_after_restart.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        status_after_restart.headers()[header::RANGE],
        format!("0-{}", part1.len() - 1).as_str()
    );

    let patch2 = app2
        .clone()
        .oneshot(
            Request::builder()
                .method("PATCH")
                .uri(&upload_loc)
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, format!("Bearer {jwt2}"))
                .header(
                    header::CONTENT_RANGE,
                    format!("{}-{}", part1.len(), full.len() - 1),
                )
                .body(Body::from(part2.to_vec()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(patch2.status(), StatusCode::ACCEPTED);

    let put_done = app2
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(format!("{upload_loc}?digest={full_digest}"))
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, format!("Bearer {jwt2}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(put_done.status(), StatusCode::CREATED);

    let pull = app2
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/v2/acme/resumable/big/blobs/{full_digest}"))
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, format!("Bearer {jwt2}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(pull.status(), StatusCode::OK);
    assert_eq!(bytes_body(pull).await, full);

    close(&server2).await;
    crate::cells::runtime::finish_shutdown(
        node2
            .node
            .shutdown(cellule::sdk::ShutdownMode::Preserve)
            .await
            .unwrap(),
    )
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "invokes external skopeo/docker CLI binaries against a live localhost listener"]
async fn live_skopeo_and_docker_oci_end_to_end() {
    let server = fixture().await;
    let app = http::router(Arc::clone(&server));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let shutdown = server.cancellation.clone();
    let serve_task = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(shutdown.cancelled_owned())
            .await
            .unwrap();
    });

    let base = format!("http://{addr}");
    let host_port = addr.to_string();
    let client = reqwest::Client::new();

    // 1. Create registry + write/read tokens via live HTTP Management API.
    let reg: RegistryRecord = client
        .post(format!("{base}/api/owners/acme/package-registries"))
        .json(&json!({
            "slug": "containers",
            "ecosystem": "oci",
            "display_name": "Acme Live OCI",
            "visibility": "private"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();

    let write_tok: CreatedRegistryToken = client
        .post(format!("{base}/api/package-registries/{}/tokens", reg.id))
        .json(&json!({ "name": "live-write", "scope": "write" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let read_tok: CreatedRegistryToken = client
        .post(format!("{base}/api/package-registries/{}/tokens", reg.id))
        .json(&json!({ "name": "live-read", "scope": "read" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();

    // 2. Build a tiny valid OCI layout locally (v1 and v2) in a temp dir so there is zero external network pull dependency.
    let tmp = tempfile::tempdir().unwrap();
    let build_oci_dir = |tag_dir: &std::path::Path, layer_payload: &[u8]| -> (String, String) {
        std::fs::create_dir_all(tag_dir.join("blobs/sha256")).unwrap();
        // Use uncompressed tar bytes so skopeo handles it natively without needing gzip external tools.
        let tar_buf = build_tar_archive("hello.txt", layer_payload);

        let layer_hex = crate::packages::storage::hex_lower(&Sha256::digest(&tar_buf));
        std::fs::write(tag_dir.join("blobs/sha256").join(&layer_hex), &tar_buf).unwrap();

        let cfg = json!({
            "architecture": "amd64",
            "os": "linux",
            "rootfs": { "type": "layers", "diff_ids": [format!("sha256:{layer_hex}")] }
        })
        .to_string()
        .into_bytes();
        let cfg_hex = crate::packages::storage::hex_lower(&Sha256::digest(&cfg));
        std::fs::write(tag_dir.join("blobs/sha256").join(&cfg_hex), &cfg).unwrap();

        let manifest = json!({
            "schemaVersion": 2,
            "mediaType": OCI_IMAGE_MANIFEST_MEDIA_TYPE,
            "config": {
                "mediaType": "application/vnd.oci.image.config.v1+json",
                "digest": format!("sha256:{cfg_hex}"),
                "size": cfg.len()
            },
            "layers": [{
                "mediaType": "application/vnd.oci.image.layer.v1.tar",
                "digest": format!("sha256:{layer_hex}"),
                "size": tar_buf.len()
            }]
        })
        .to_string()
        .into_bytes();
        let manifest_hex = crate::packages::storage::hex_lower(&Sha256::digest(&manifest));
        std::fs::write(tag_dir.join("blobs/sha256").join(&manifest_hex), &manifest).unwrap();

        std::fs::write(
            tag_dir.join("oci-layout"),
            r#"{"imageLayoutVersion":"1.0.0"}"#,
        )
        .unwrap();
        std::fs::write(
            tag_dir.join("index.json"),
            json!({
                "schemaVersion": 2,
                "mediaType": OCI_IMAGE_INDEX_MEDIA_TYPE,
                "manifests": [{
                    "mediaType": OCI_IMAGE_MANIFEST_MEDIA_TYPE,
                    "digest": format!("sha256:{manifest_hex}"),
                    "size": manifest.len()
                }]
            })
            .to_string(),
        )
        .unwrap();
        (
            format!("sha256:{manifest_hex}"),
            format!("sha256:{layer_hex}"),
        )
    };

    let v1_dir = tmp.path().join("oci-v1");
    let v2_dir = tmp.path().join("oci-v2");
    let (_v1_local_digest, _v1_layer) = build_oci_dir(&v1_dir, b"crab-oci-v1\n");
    let (_v2_local_digest, _v2_layer) = build_oci_dir(&v2_dir, b"crab-oci-v2\n");

    let run_skopeo = |args: &[&str]| -> std::process::Output {
        std::process::Command::new("skopeo")
            .args(args)
            .output()
            .expect("skopeo binary must be installed")
    };

    // Unauthenticated skopeo inspect must fail with 401.
    let unauth = run_skopeo(&[
        "inspect",
        "--tls-verify=false",
        &format!("docker://{host_port}/acme/containers/hello:latest"),
    ]);
    assert!(
        !unauth.status.success(),
        "unauthenticated inspect unexpectedly succeeded"
    );

    // Push v1 and v2 (as :v1 and :latest) using skopeo + write token.
    let write_creds = format!("crab:{}", write_tok.secret);
    let read_creds = format!("crab:{}", read_tok.secret);
    for (src, tag) in [(&v1_dir, "v1"), (&v2_dir, "latest")] {
        let push = run_skopeo(&[
            "copy",
            "--dest-tls-verify=false",
            "--dest-creds",
            &write_creds,
            &format!("oci:{}", src.display()),
            &format!("docker://{host_port}/acme/containers/hello:{tag}"),
        ]);
        assert!(
            push.status.success(),
            "skopeo push {tag} failed: {}",
            String::from_utf8_lossy(&push.stderr)
        );
    }

    // Read token cannot push.
    let denied_push = run_skopeo(&[
        "copy",
        "--dest-tls-verify=false",
        "--dest-creds",
        &read_creds,
        &format!("oci:{}", v1_dir.display()),
        &format!("docker://{host_port}/acme/containers/hello:denied"),
    ]);
    assert!(
        !denied_push.status.success(),
        "read-only token push unexpectedly succeeded"
    );

    // Inspect pushed :v1 and :latest digests (skopeo may compress layers on push).
    let inspect_v1 = run_skopeo(&[
        "inspect",
        "--tls-verify=false",
        "--creds",
        &read_creds,
        &format!("docker://{host_port}/acme/containers/hello:v1"),
    ]);
    assert!(
        inspect_v1.status.success(),
        "skopeo inspect :v1 failed: {}",
        String::from_utf8_lossy(&inspect_v1.stderr)
    );
    let inspect_v1_json: Value = serde_json::from_slice(&inspect_v1.stdout).unwrap();
    let v1_digest = inspect_v1_json["Digest"].as_str().unwrap().to_owned();

    let inspect_v2 = run_skopeo(&[
        "inspect",
        "--tls-verify=false",
        "--creds",
        &read_creds,
        &format!("docker://{host_port}/acme/containers/hello:latest"),
    ]);
    assert!(
        inspect_v2.status.success(),
        "skopeo inspect :latest failed: {}",
        String::from_utf8_lossy(&inspect_v2.stderr)
    );
    let inspect_v2_json: Value = serde_json::from_slice(&inspect_v2.stdout).unwrap();
    let v2_digest = inspect_v2_json["Digest"].as_str().unwrap().to_owned();
    assert_ne!(v1_digest, v2_digest);

    // Pull by exact @sha256 digest with read token and verify manifest digest equality.
    let pulled_dir = tmp.path().join("pulled-v1");
    let pull = run_skopeo(&[
        "copy",
        "--src-tls-verify=false",
        "--src-creds",
        &read_creds,
        &format!("docker://{host_port}/acme/containers/hello@{v1_digest}"),
        &format!("oci:{}", pulled_dir.display()),
    ]);
    assert!(
        pull.status.success(),
        "skopeo pull by digest failed: {}",
        String::from_utf8_lossy(&pull.stderr)
    );
    let pulled_idx: Value =
        serde_json::from_slice(&std::fs::read(pulled_dir.join("index.json")).unwrap()).unwrap();
    assert_eq!(pulled_idx["manifests"][0]["digest"], v1_digest);

    // CAS-rollback :latest -> v1 and re-inspect.
    client
        .put(format!("{base}/api/package-registries/{}/aliases", reg.id))
        .json(&json!({
            "image": "hello",
            "tag": "latest",
            "target_digest": v1_digest,
            "expected_revision": 1
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    let inspect_rolled_back = run_skopeo(&[
        "inspect",
        "--tls-verify=false",
        "--creds",
        &read_creds,
        &format!("docker://{host_port}/acme/containers/hello:latest"),
    ]);
    assert!(inspect_rolled_back.status.success());
    let inspect_rb_json: Value = serde_json::from_slice(&inspect_rolled_back.stdout).unwrap();
    assert_eq!(inspect_rb_json["Digest"], v1_digest);

    // Revoke read token and confirm immediate pull denial.
    client
        .delete(format!(
            "{base}/api/package-registries/{}/tokens/{}",
            reg.id, read_tok.summary.token_id
        ))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    let after_revoke = run_skopeo(&[
        "inspect",
        "--tls-verify=false",
        "--creds",
        &read_creds,
        &format!("docker://{host_port}/acme/containers/hello:latest"),
    ]);
    assert!(
        !after_revoke.status.success(),
        "revoked token inspect unexpectedly succeeded"
    );

    // Round-trip a real Docker daemon image via `docker import` -> registry -> `docker inspect`.
    struct DockerImageGuard;
    impl Drop for DockerImageGuard {
        fn drop(&mut self) {
            let _ = std::process::Command::new("docker")
                .args(["rmi", "-f", "crab-oci-e2e:local", "crab-oci-e2e:pulled"])
                .output();
        }
    }
    let _docker_cleanup = DockerImageGuard;
    let _ = std::process::Command::new("docker")
        .args(["rmi", "-f", "crab-oci-e2e:local", "crab-oci-e2e:pulled"])
        .output();

    let docker_host = std::env::var("DOCKER_HOST")
        .ok()
        .filter(|v| !v.is_empty())
        .or_else(|| {
            std::process::Command::new("docker")
                .args([
                    "context",
                    "inspect",
                    "--format",
                    "{{.Endpoints.docker.Host}}",
                ])
                .output()
                .ok()
                .filter(|out| out.status.success())
                .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
                .filter(|host| !host.is_empty())
        });
    let layer_blob = v1_dir
        .join("blobs/sha256")
        .join(_v1_layer.strip_prefix("sha256:").unwrap());
    let imported = std::process::Command::new("docker")
        .args(["import", layer_blob.to_str().unwrap(), "crab-oci-e2e:local"])
        .output();
    if let Ok(imported) = imported
        && imported.status.success()
    {
        let mut push_args = vec![
            "copy",
            "--dest-tls-verify=false",
            "--dest-creds",
            &write_creds,
        ];
        if let Some(host) = &docker_host {
            push_args.extend(["--src-daemon-host", host.as_str()]);
        }
        let dest_ref = format!("docker://{host_port}/acme/containers/from-docker:v1");
        push_args.extend(["docker-daemon:crab-oci-e2e:local", dest_ref.as_str()]);
        let push_docker = run_skopeo(&push_args);
        assert!(
            push_docker.status.success(),
            "push from docker daemon failed: {}",
            String::from_utf8_lossy(&push_docker.stderr)
        );

        let mut pull_args = vec![
            "copy",
            "--src-tls-verify=false",
            "--src-creds",
            &write_creds,
        ];
        if let Some(host) = &docker_host {
            pull_args.extend(["--dest-daemon-host", host.as_str()]);
        }
        pull_args.extend([dest_ref.as_str(), "docker-daemon:crab-oci-e2e:pulled"]);
        let pull_docker = run_skopeo(&pull_args);
        assert!(
            pull_docker.status.success(),
            "pull to docker daemon failed: {}",
            String::from_utf8_lossy(&pull_docker.stderr)
        );
        let inspect_daemon = std::process::Command::new("docker")
            .args(["inspect", "crab-oci-e2e:pulled"])
            .output()
            .unwrap();
        assert!(inspect_daemon.status.success());
    }

    server.cancellation.cancel();
    serve_task.await.unwrap();
    close(&server).await;
}

fn tar_find_file_contents(tar_bytes: &[u8], target: &str) -> Option<Vec<u8>> {
    let mut offset = 0;
    while offset + 512 <= tar_bytes.len() {
        let header = &tar_bytes[offset..offset + 512];
        if header.iter().all(|&b| b == 0) {
            break;
        }
        let name_end = header[..100].iter().position(|&b| b == 0).unwrap_or(100);
        let name = std::str::from_utf8(&header[..name_end]).ok()?;
        let size_str = std::str::from_utf8(&header[124..136])
            .ok()?
            .trim_matches(['\0', ' ']);
        let size = usize::from_str_radix(size_str, 8).unwrap_or(0);
        offset += 512;
        let payload_end = offset.checked_add(size)?;
        if payload_end > tar_bytes.len() {
            break;
        }
        if name == target || name.strip_prefix("./") == Some(target) {
            return Some(tar_bytes[offset..payload_end].to_vec());
        }
        offset += size.div_ceil(512) * 512;
    }
    None
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires docker daemon (e.g. Colima) available on host"]
async fn live_docker_login_push_pull_end_to_end() {
    use std::io::Write;
    use std::process::{Child, Command, Stdio};

    let server = fixture().await;
    let app = http::router(Arc::clone(&server));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let port = addr.port();
    let shutdown = server.cancellation.clone();
    let serve_task = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(shutdown.cancelled_owned())
            .await
            .unwrap();
    });

    let base = format!("http://{addr}");
    let host_port = addr.to_string();
    let client = reqwest::Client::new();

    let reg: RegistryRecord = client
        .post(format!("{base}/api/owners/acme/package-registries"))
        .json(&json!({
            "slug": "containers",
            "ecosystem": "oci",
            "display_name": "Acme Live Docker OCI",
            "visibility": "private"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();

    let write_tok: CreatedRegistryToken = client
        .post(format!("{base}/api/package-registries/{}/tokens", reg.id))
        .json(&json!({ "name": "docker-write", "scope": "write" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let read_tok: CreatedRegistryToken = client
        .post(format!("{base}/api/package-registries/{}/tokens", reg.id))
        .json(&json!({ "name": "docker-read", "scope": "read" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();

    let docker_host = std::env::var("DOCKER_HOST")
        .ok()
        .filter(|v| !v.is_empty())
        .or_else(|| {
            Command::new("docker")
                .args([
                    "context",
                    "inspect",
                    "--format",
                    "{{.Endpoints.docker.Host}}",
                ])
                .output()
                .ok()
                .filter(|out| out.status.success())
                .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
                .filter(|host| !host.is_empty())
        })
        .expect("docker daemon host should be discoverable");

    struct TunnelGuard(Option<Child>);
    impl Drop for TunnelGuard {
        fn drop(&mut self) {
            if let Some(mut child) = self.0.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    let ssh_config_path = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .map(|home| home.join(".colima/_lima/colima/ssh.config"))
        .filter(|p| p.exists());
    let _tunnel = if docker_host.contains(".colima")
        && let Some(ssh_cfg) = ssh_config_path
    {
        let forward = format!("127.0.0.1:{port}:127.0.0.1:{port}");
        let mut child = Command::new("ssh")
            .args([
                "-F",
                ssh_cfg.to_str().unwrap(),
                "-o",
                "ControlMaster=no",
                "-o",
                "ControlPath=none",
                "-o",
                "ExitOnForwardFailure=yes",
                "-N",
                "-R",
                &forward,
                "lima-colima",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("failed to spawn Colima reverse SSH tunnel");

        let mut ready = false;
        for _ in 0..25 {
            if let Some(status) = child.try_wait().unwrap() {
                let mut err = String::new();
                if let Some(mut stderr) = child.stderr.take() {
                    let _ = std::io::Read::read_to_string(&mut stderr, &mut err);
                }
                panic!("Colima reverse SSH tunnel exited early ({status}): {err}");
            }
            let probe = Command::new("ssh")
                .args([
                    "-F",
                    ssh_cfg.to_str().unwrap(),
                    "-o",
                    "ControlMaster=no",
                    "-o",
                    "ControlPath=none",
                    "lima-colima",
                    &format!("nc -z 127.0.0.1 {port} >/dev/null 2>&1 || curl -s -o /dev/null http://127.0.0.1:{port}/v2/"),
                ])
                .output();
            if probe.is_ok_and(|out| out.status.success()) {
                ready = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
        assert!(
            ready,
            "Colima reverse SSH tunnel did not become ready on port {port}"
        );
        TunnelGuard(Some(child))
    } else {
        TunnelGuard(None)
    };

    let tmp = tempfile::tempdir().unwrap();
    let docker_config = tmp.path().join("docker-config");
    std::fs::create_dir_all(&docker_config).unwrap();
    std::fs::write(docker_config.join("config.json"), "{}").unwrap();

    let v1_ref = format!("{host_port}/acme/containers/docker-e2e:v1");
    let latest_ref = format!("{host_port}/acme/containers/docker-e2e:latest");
    let denied_ref = format!("{host_port}/acme/containers/docker-e2e:denied");
    let repo_prefix = format!("{host_port}/acme/containers/docker-e2e");

    struct DockerCleanup {
        docker_host: String,
        docker_config: std::path::PathBuf,
        refs: Vec<String>,
        container: Option<String>,
    }
    impl Drop for DockerCleanup {
        fn drop(&mut self) {
            if let Some(cid) = self.container.take() {
                let _ = Command::new("docker")
                    .env("DOCKER_HOST", &self.docker_host)
                    .env("DOCKER_CONFIG", &self.docker_config)
                    .args(["rm", "-f", &cid])
                    .output();
            }
            if !self.refs.is_empty() {
                let mut cmd = Command::new("docker");
                cmd.env("DOCKER_HOST", &self.docker_host)
                    .env("DOCKER_CONFIG", &self.docker_config)
                    .arg("rmi")
                    .arg("-f");
                for r in &self.refs {
                    cmd.arg(r);
                }
                let _ = cmd.output();
            }
        }
    }

    let mut cleanup = DockerCleanup {
        docker_host: docker_host.clone(),
        docker_config: docker_config.clone(),
        refs: vec![v1_ref.clone(), latest_ref.clone(), denied_ref.clone()],
        container: None,
    };

    let run_docker = |args: &[&str]| -> std::process::Output {
        Command::new("docker")
            .env("DOCKER_HOST", &docker_host)
            .env("DOCKER_CONFIG", &docker_config)
            .args(args)
            .output()
            .expect("docker binary must execute")
    };
    let run_docker_stdin = |args: &[&str], stdin_bytes: &[u8]| -> std::process::Output {
        let mut child = Command::new("docker")
            .env("DOCKER_HOST", &docker_host)
            .env("DOCKER_CONFIG", &docker_config)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("docker binary must spawn");
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(stdin_bytes).unwrap();
        }
        child.wait_with_output().unwrap()
    };

    // 1. Invalid `docker login` fails.
    let bad_login = run_docker_stdin(
        &["login", &host_port, "-u", "crab", "--password-stdin"],
        b"wrong-password\n",
    );
    assert!(
        !bad_login.status.success(),
        "invalid docker login unexpectedly succeeded"
    );

    // 2. Valid `docker login` with write token succeeds and persists auth in isolated config.
    let ok_login = run_docker_stdin(
        &["login", &host_port, "-u", "crab", "--password-stdin"],
        format!("{}\n", write_tok.secret).as_bytes(),
    );
    assert!(
        ok_login.status.success(),
        "docker login failed: {}\n{}",
        String::from_utf8_lossy(&ok_login.stdout),
        String::from_utf8_lossy(&ok_login.stderr)
    );
    let saved_cfg: Value =
        serde_json::from_str(&std::fs::read_to_string(docker_config.join("config.json")).unwrap())
            .unwrap();
    assert!(
        saved_cfg["auths"][&host_port].is_object(),
        "expected auth entry in isolated docker config.json"
    );

    // 3. `docker import` tar payload and `docker push` `:v1` and `:latest`.
    let tar_bytes = build_tar_archive("hello.txt", b"crab-docker-e2e-v1\n");
    let tar_path = tmp.path().join("layer.tar");
    std::fs::write(&tar_path, &tar_bytes).unwrap();

    let import_out = run_docker(&["import", tar_path.to_str().unwrap(), &v1_ref]);
    assert!(
        import_out.status.success(),
        "docker import failed: {}",
        String::from_utf8_lossy(&import_out.stderr)
    );

    let push_v1 = run_docker(&["push", &v1_ref]);
    assert!(
        push_v1.status.success(),
        "docker push :v1 failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&push_v1.stdout),
        String::from_utf8_lossy(&push_v1.stderr)
    );

    assert!(run_docker(&["tag", &v1_ref, &latest_ref]).status.success());
    let push_latest = run_docker(&["push", &latest_ref]);
    assert!(
        push_latest.status.success(),
        "docker push :latest failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&push_latest.stdout),
        String::from_utf8_lossy(&push_latest.stderr)
    );

    let inspect = run_docker(&["buildx", "imagetools", "inspect", "--raw", &v1_ref]);
    assert!(
        inspect.status.success(),
        "Buildx failed to inspect the published image"
    );
    let manifest: Value = serde_json::from_slice(&inspect.stdout).unwrap();
    assert_eq!(manifest["schemaVersion"], 2);
    assert!(
        manifest["layers"]
            .as_array()
            .is_some_and(|layers| !layers.is_empty())
    );

    // 4. Verify Management API lists `docker-e2e`.
    let images_json: Value = client
        .get(format!("{base}/api/package-registries/{}/images", reg.id))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let image_names: Vec<&str> = images_json["summaries"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["image"].as_str())
        .collect();
    assert!(
        image_names.contains(&"docker-e2e"),
        "expected docker-e2e in images list, got {images_json}"
    );

    let digest_inspect = run_docker(&["inspect", "--format", "{{index .RepoDigests 0}}", &v1_ref]);
    assert!(digest_inspect.status.success());
    let repo_digest_ref = String::from_utf8_lossy(&digest_inspect.stdout)
        .trim()
        .to_owned();
    assert!(
        repo_digest_ref.starts_with(&format!("{repo_prefix}@sha256:")),
        "expected repo digest ref, got {repo_digest_ref}"
    );
    cleanup.refs.push(repo_digest_ref.clone());

    // 5. Remove local images and `docker pull` by tag, then verify exact rootfs payload via `docker export`.
    assert!(
        run_docker(&["rmi", "-f", &v1_ref, &latest_ref])
            .status
            .success()
    );

    let pull_v1 = run_docker(&["pull", &v1_ref]);
    assert!(
        pull_v1.status.success(),
        "docker pull :v1 failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&pull_v1.stdout),
        String::from_utf8_lossy(&pull_v1.stderr)
    );

    let create_out = run_docker(&["create", &v1_ref, "/dummy"]);
    assert!(
        create_out.status.success(),
        "docker create failed: {}",
        String::from_utf8_lossy(&create_out.stderr)
    );
    let cid = String::from_utf8_lossy(&create_out.stdout)
        .trim()
        .to_owned();
    cleanup.container = Some(cid.clone());

    let export_out = run_docker(&["export", &cid]);
    assert!(
        export_out.status.success(),
        "docker export failed: {}",
        String::from_utf8_lossy(&export_out.stderr)
    );
    assert_eq!(
        tar_find_file_contents(&export_out.stdout, "hello.txt").as_deref(),
        Some(b"crab-docker-e2e-v1\n".as_slice())
    );
    let _ = run_docker(&["rm", "-f", &cid]);
    cleanup.container = None;

    // 6. Remove local image again and `docker pull` by immutable `@sha256:` digest.
    assert!(run_docker(&["rmi", "-f", &v1_ref]).status.success());
    let pull_digest = run_docker(&["pull", &repo_digest_ref]);
    assert!(
        pull_digest.status.success(),
        "docker pull @sha256 failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&pull_digest.stdout),
        String::from_utf8_lossy(&pull_digest.stderr)
    );

    // 7. `docker logout` -> `docker login` with read-only token: pull succeeds, push fails.
    assert!(run_docker(&["logout", &host_port]).status.success());
    let read_login = run_docker_stdin(
        &["login", &host_port, "-u", "crab", "--password-stdin"],
        format!("{}\n", read_tok.secret).as_bytes(),
    );
    assert!(
        read_login.status.success(),
        "read-only docker login failed: {}",
        String::from_utf8_lossy(&read_login.stderr)
    );
    assert!(
        run_docker(&["tag", &repo_digest_ref, &denied_ref])
            .status
            .success()
    );
    assert!(
        run_docker(&["rmi", "-f", &repo_digest_ref])
            .status
            .success()
    );

    let pull_with_read = run_docker(&["pull", &v1_ref]);
    assert!(
        pull_with_read.status.success(),
        "read-only docker pull failed: {}",
        String::from_utf8_lossy(&pull_with_read.stderr)
    );
    let push_with_read = run_docker(&["push", &denied_ref]);
    assert!(
        !push_with_read.status.success(),
        "read-only docker push unexpectedly succeeded"
    );

    // 8. Revoke read token and verify `docker login` and uncached `docker pull` fail immediately.
    client
        .delete(format!(
            "{base}/api/package-registries/{}/tokens/{}",
            reg.id, read_tok.summary.token_id
        ))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    let revoked_login = run_docker_stdin(
        &["login", &host_port, "-u", "crab", "--password-stdin"],
        format!("{}\n", read_tok.secret).as_bytes(),
    );
    assert!(
        !revoked_login.status.success(),
        "revoked token docker login unexpectedly succeeded"
    );
    assert!(run_docker(&["rmi", "-f", &v1_ref]).status.success());
    let revoked_pull = run_docker(&["pull", &v1_ref]);
    assert!(
        !revoked_pull.status.success(),
        "revoked token docker pull unexpectedly succeeded"
    );

    assert!(run_docker(&["logout", &host_port]).status.success());

    drop(cleanup);
    drop(_tunnel);
    server.cancellation.cancel();
    serve_task.await.unwrap();
    close(&server).await;
}

fn fill_prng_bytes(buf: &mut [u8], mut seed: u64) {
    let (chunks, rem) = buf.as_chunks_mut::<8>();
    for chunk in chunks {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        *chunk = seed.to_le_bytes();
    }
    if !rem.is_empty() {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        let tail = seed.to_le_bytes();
        rem.copy_from_slice(&tail[..rem.len()]);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn oci_xet_chunk_dedup_delta_push_and_range_pull() {
    use crate::cells::{
        Address,
        package_registry::blobs::{BlobStorageKind, GetRepoBlob, GetRepoBlobInput},
    };

    let mut server = fixture().await;
    {
        let mutable = Arc::get_mut(&mut server).unwrap();
        let storage = mutable
            .package_storage
            .take()
            .unwrap()
            .with_xet_config(true, 256 * 1024);
        mutable.package_storage = Some(storage);
    }
    let app = http::router(Arc::clone(&server));

    let registry = create_test_registry(&app, "acme", "xet-oci", RegistryVisibility::Private).await;
    let write_tok = create_test_token(&app, registry.id, "push", TokenScope::Write).await;
    let jwt = exchange_bearer(
        &app,
        &write_tok.secret,
        &["repository:acme/xet-oci/model:pull,push"],
    )
    .await;

    // 1. Push a 2 MiB incompressible v1 blob -> stored as Xet.
    let mut v1 = vec![0_u8; 2 * 1024 * 1024];
    fill_prng_bytes(&mut v1, 0x9e37_79b9_7f4a_7c15);
    let v1_digest = push_blob_monolithic(&app, &jwt, "acme/xet-oci/model", &v1).await;

    let cells = server.cells().unwrap();
    let v1_blob = cells
        .query::<GetRepoBlob>(
            Address::PackageRegistry(registry.id),
            None,
            GetRepoBlobInput {
                image: "model".into(),
                digest: v1_digest,
            },
        )
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(v1_blob.storage_kind, BlobStorageKind::Xet);

    let storage = server.package_storage.as_ref().unwrap();
    let stats_v1 = storage.last_xet_stats().unwrap();
    assert_eq!(stats_v1.reused_chunks, 0);
    assert!(stats_v1.new_chunks > 0);
    assert!(stats_v1.new_xorbs >= 1);
    assert!(stats_v1.recipe_bytes_written > 0);

    // 2. Mutate 64 KiB in the middle (offset 1 MiB) and push v2 -> high Xet chunk reuse.
    let mut v2 = v1.clone();
    fill_prng_bytes(
        &mut v2[1024 * 1024..1024 * 1024 + 64 * 1024],
        0xdead_beef_cafe_babe,
    );
    let v2_digest = push_blob_monolithic(&app, &jwt, "acme/xet-oci/model", &v2).await;

    let stats_v2 = storage.last_xet_stats().unwrap();
    let reuse_pct = (stats_v2.reused_bytes * 100) / (v2.len() as u64);
    assert!(
        reuse_pct >= 85,
        "expected >= 85% chunk reuse on 64 KiB middle delta, got {reuse_pct}% ({stats_v2:?})"
    );
    assert!(
        stats_v2.xorb_bytes_written < 512 * 1024,
        "expected small delta xorb write, got {} bytes",
        stats_v2.xorb_bytes_written
    );

    // 3. Full pull + RFC 9110 Range pull across chunk boundaries around the mutated slice.
    let pull_full = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/v2/acme/xet-oci/model/blobs/{v2_digest}"))
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, format!("Bearer {jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(pull_full.status(), StatusCode::OK);
    assert_eq!(bytes_body(pull_full).await, v2);

    let range_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/v2/acme/xet-oci/model/blobs/{v2_digest}"))
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, format!("Bearer {jwt}"))
                .header(header::RANGE, "bytes=1000000-1150000")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(range_resp.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        range_resp.headers()[header::CONTENT_RANGE],
        "bytes 1000000-1150000/2097152"
    );
    assert_eq!(bytes_body(range_resp).await, v2[1_000_000..=1_150_000]);

    // 4. Cold-cache reconstruction after clearing in-memory Xet metadata caches.
    storage.clear_xet_caches().await;

    let cold_full = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/v2/acme/xet-oci/model/blobs/{v2_digest}"))
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, format!("Bearer {jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cold_full.status(), StatusCode::OK);
    assert_eq!(bytes_body(cold_full).await, v2);

    let cold_range = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/v2/acme/xet-oci/model/blobs/{v2_digest}"))
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, format!("Bearer {jwt}"))
                .header(header::RANGE, "bytes=1000000-1150000")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cold_range.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(bytes_body(cold_range).await, v2[1_000_000..=1_150_000]);

    close(&server).await;
}

async fn perf_fixture_on_disk(
    root: &std::path::Path,
    xet_enabled: bool,
) -> Arc<crate::server::Server> {
    crate::tests::server::init_test_tracing();
    let store_dir = root.join("store");
    let staging_dir = root.join("staging");
    std::fs::create_dir_all(&store_dir).unwrap();
    std::fs::create_dir_all(&staging_dir).unwrap();

    let store = crab_storage::Store::new(Arc::new(
        object_store::local::LocalFileSystem::new_with_prefix(&store_dir).unwrap(),
    ));
    let mut server = crate::tests::server::fixture_with_store(store.clone()).await;
    let cells = crate::cells::runtime::TestRuntime::start("127.0.0.1:8788".parse().unwrap()).await;
    for repository in server.repositories.values() {
        cells
            .client
            .repository(repository.id)
            .unwrap()
            .client
            .initialize(repository.id)
            .await
            .unwrap();
    }
    let mutable = Arc::get_mut(&mut server).unwrap();
    mutable.cells = Some(cells.client.clone());
    mutable.cell_test_runtime = Some(cells);
    mutable.local_staging = crate::local_disk::LocalStaging::new(
        staging_dir,
        crate::local_disk::DiskBudget::new(16 * 1024 * 1024 * 1024),
        0,
    )
    .unwrap();
    mutable.package_storage = Some(
        crate::packages::PackageStorageRoot::new(store, "perf".into())
            .with_xet_config(xet_enabled, 16 * 1024 * 1024),
    );
    server
}

fn dir_size_bytes(path: &std::path::Path) -> u64 {
    let mut total = 0_u64;
    let Ok(entries) = std::fs::read_dir(path) else {
        return 0;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if let Ok(meta) = entry.metadata() {
            if meta.is_dir() {
                total = total.saturating_add(dir_size_bytes(&p));
            } else if meta.is_file() {
                total = total.saturating_add(meta.len());
            }
        }
    }
    total
}

fn rss_mib() -> f64 {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
    let mut sys = System::new();
    let pid = Pid::from_u32(std::process::id());
    sys.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[pid]),
        false,
        ProcessRefreshKind::nothing().with_memory(),
    );
    sys.process(pid)
        .map(|p| p.memory() as f64 / (1024.0 * 1024.0))
        .unwrap_or(0.0)
}

fn write_4gb_tar(path: &std::path::Path, base_mib: u64, delta_mib: u64, delta_seed: u64) {
    use std::io::Write;
    let file = std::fs::File::create(path).unwrap();
    let mut writer = std::io::BufWriter::with_capacity(8 * 1024 * 1024, file);
    let base_bytes = base_mib * 1024 * 1024;
    let delta_bytes = delta_mib * 1024 * 1024;

    let mut chunk = vec![0_u8; 8 * 1024 * 1024];
    writer
        .write_all(&write_tar_header("base.bin", base_bytes))
        .unwrap();
    let base_chunks = (base_bytes / chunk.len() as u64) as usize;
    for idx in 0..base_chunks {
        fill_prng_bytes(
            &mut chunk,
            0x9e37_79b9_7f4a_7c15_u64.wrapping_add(idx as u64),
        );
        writer.write_all(&chunk).unwrap();
    }

    writer
        .write_all(&write_tar_header("delta.bin", delta_bytes))
        .unwrap();
    let delta_chunks = (delta_bytes / chunk.len() as u64) as usize;
    for idx in 0..delta_chunks {
        fill_prng_bytes(&mut chunk, delta_seed.wrapping_add(idx as u64));
        writer.write_all(&chunk).unwrap();
    }

    writer.write_all(&[0_u8; 1024]).unwrap();
    writer.flush().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "4.0 GiB release perf benchmark against Colima Docker & OCI Xet"]
async fn perf_4gb_docker_and_xet_delta_push_pull() {
    use bytes::Bytes;
    use futures_util::StreamExt;
    use std::io::Write;
    use std::process::{Child, Command, Stdio};
    use std::time::Instant;

    const WORKSPACE_VOLUME: &str = "/Volumes/Workspace/CrabBuild";
    const BASE_MIB: u64 = 4056;
    const DELTA_MIB: u64 = 40;
    const TOTAL_MIB: f64 = 4096.0;
    const CHUNK_MIB: usize = 4 * 1024 * 1024;
    const FOUR_GIB_BYTES: u64 = 4 * 1024 * 1024 * 1024;
    const TWO_GIB_BYTES: u64 = 2 * 1024 * 1024 * 1024;
    const DELTA_40MIB_BYTES: u64 = 40 * 1024 * 1024;

    assert!(
        std::path::Path::new(WORKSPACE_VOLUME).is_dir(),
        "{WORKSPACE_VOLUME} must be mounted for 4 GiB perf scratch storage"
    );
    let perf_root = tempfile::Builder::new()
        .prefix("oci-perf-")
        .tempdir_in(WORKSPACE_VOLUME)
        .unwrap();

    // Generate v1 (4056 MiB base + 40 MiB v1) and v2 (identical 4056 MiB base + 40 MiB v2) once.
    let gen_start = Instant::now();
    let v1_tar = perf_root.path().join("v1-4gb.tar");
    let v2_tar = perf_root.path().join("v2-4gb.tar");
    write_4gb_tar(&v1_tar, BASE_MIB, DELTA_MIB, 0x1111_2222_3333_4444);
    write_4gb_tar(&v2_tar, BASE_MIB, DELTA_MIB, 0xaaaa_bbbb_cccc_dddd);
    eprintln!(
        "[perf] generated 2x 4.0 GiB tar fixtures on Workspace volume in {:.2}s",
        gen_start.elapsed().as_secs_f64()
    );

    let docker_host = std::env::var("DOCKER_HOST")
        .ok()
        .filter(|v| !v.is_empty())
        .or_else(|| {
            Command::new("docker")
                .args([
                    "context",
                    "inspect",
                    "--format",
                    "{{.Endpoints.docker.Host}}",
                ])
                .output()
                .ok()
                .filter(|out| out.status.success())
                .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
                .filter(|host| !host.is_empty())
        })
        .expect("docker daemon host must be discoverable");

    #[derive(Debug)]
    struct ModeMetrics {
        mode: &'static str,
        push_v1_secs: f64,
        push_v1_store_bytes: u64,
        push_v2_secs: f64,
        push_v2_delta_bytes: u64,
        total_store_bytes: u64,
        pull_v2_secs: f64,
        xet_v2_reuse_pct: Option<f64>,
        xet_v2_xorbs_bytes: Option<u64>,
        peak_rss_mib: f64,
    }

    let mut results = Vec::new();
    for (mode_name, xet_enabled) in [("whole-object", false), ("xet", true)] {
        let mode_dir = perf_root.path().join(mode_name);
        std::fs::create_dir_all(&mode_dir).unwrap();
        let store_dir = mode_dir.join("store");

        let server = perf_fixture_on_disk(&mode_dir, xet_enabled).await;
        let app = http::router(Arc::clone(&server));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let port = addr.port();
        let shutdown = server.cancellation.clone();
        let serve_task = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(shutdown.cancelled_owned())
                .await
                .unwrap();
        });

        let base = format!("http://{addr}");
        let host_port = addr.to_string();
        let client = reqwest::Client::new();

        let reg: RegistryRecord = client
            .post(format!("{base}/api/owners/acme/package-registries"))
            .json(&json!({
                "slug": "perf-containers",
                "ecosystem": "oci",
                "display_name": "Perf 4GB OCI",
                "visibility": "private"
            }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let write_tok: CreatedRegistryToken = client
            .post(format!("{base}/api/package-registries/{}/tokens", reg.id))
            .json(&json!({ "name": "perf-write", "scope": "write" }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();

        struct TunnelGuard(Option<Child>);
        impl Drop for TunnelGuard {
            fn drop(&mut self) {
                if let Some(mut child) = self.0.take() {
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }
        }
        let ssh_config_path = std::env::var_os("HOME")
            .map(std::path::PathBuf::from)
            .map(|home| home.join(".colima/_lima/colima/ssh.config"))
            .filter(|p| p.exists());
        let _tunnel = if docker_host.contains(".colima")
            && let Some(ssh_cfg) = ssh_config_path
        {
            let forward = format!("127.0.0.1:{port}:127.0.0.1:{port}");
            let child = Command::new("ssh")
                .args([
                    "-F",
                    ssh_cfg.to_str().unwrap(),
                    "-o",
                    "ControlMaster=no",
                    "-o",
                    "ControlPath=none",
                    "-o",
                    "ExitOnForwardFailure=yes",
                    "-N",
                    "-R",
                    &forward,
                    "lima-colima",
                ])
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let mut ready = false;
            for _ in 0..25 {
                let probe = Command::new("ssh")
                    .args([
                        "-F",
                        ssh_cfg.to_str().unwrap(),
                        "-o",
                        "ControlMaster=no",
                        "-o",
                        "ControlPath=none",
                        "lima-colima",
                        &format!("curl -s -o /dev/null http://127.0.0.1:{port}/v2/"),
                    ])
                    .output();
                if probe.is_ok_and(|o| o.status.success()) {
                    ready = true;
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            }
            assert!(ready, "Colima tunnel failed to start for {mode_name}");
            TunnelGuard(Some(child))
        } else {
            TunnelGuard(None)
        };

        let docker_cfg = mode_dir.join("docker-config");
        std::fs::create_dir_all(&docker_cfg).unwrap();
        std::fs::write(docker_cfg.join("config.json"), "{}").unwrap();

        let v1_ref = format!("{host_port}/acme/perf-containers/big:v1");
        let v2_ref = format!("{host_port}/acme/perf-containers/big:v2");

        struct ImgGuard {
            docker_host: String,
            docker_cfg: std::path::PathBuf,
            refs: Vec<String>,
        }
        impl Drop for ImgGuard {
            fn drop(&mut self) {
                let mut cmd = Command::new("docker");
                cmd.env("DOCKER_HOST", &self.docker_host)
                    .env("DOCKER_CONFIG", &self.docker_cfg)
                    .args(["rmi", "-f"]);
                for r in &self.refs {
                    cmd.arg(r);
                }
                let _ = cmd.output();
            }
        }
        let _img_guard = ImgGuard {
            docker_host: docker_host.clone(),
            docker_cfg: docker_cfg.clone(),
            refs: vec![v1_ref.clone(), v2_ref.clone()],
        };

        let run_docker = |args: &[&str]| {
            Command::new("docker")
                .env("DOCKER_HOST", &docker_host)
                .env("DOCKER_CONFIG", &docker_cfg)
                .args(args)
                .output()
                .unwrap()
        };

        let mut login_child = Command::new("docker")
            .env("DOCKER_HOST", &docker_host)
            .env("DOCKER_CONFIG", &docker_cfg)
            .args(["login", &host_port, "-u", "crab", "--password-stdin"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        login_child
            .stdin
            .take()
            .unwrap()
            .write_all(format!("{}\n", write_tok.secret).as_bytes())
            .unwrap();
        let login_out = login_child.wait_with_output().unwrap();
        assert!(login_out.status.success());

        // Push v1 (4.0 GiB).
        assert!(
            run_docker(&["import", v1_tar.to_str().unwrap(), &v1_ref])
                .status
                .success()
        );
        let t0 = Instant::now();
        let push_v1 = run_docker(&["push", &v1_ref]);
        let push_v1_secs = t0.elapsed().as_secs_f64();
        assert!(
            push_v1.status.success(),
            "push v1 failed ({mode_name}): {}",
            String::from_utf8_lossy(&push_v1.stderr)
        );
        let push_v1_store_bytes = dir_size_bytes(&store_dir);
        let mut peak_rss_mib = rss_mib();
        assert!(run_docker(&["rmi", "-f", &v1_ref]).status.success());
        eprintln!(
            "[perf][{mode_name}] docker push v1: {push_v1_secs:.2}s ({:.1} MiB/s), store={:.1} MiB, rss={peak_rss_mib:.1} MiB",
            TOTAL_MIB / push_v1_secs,
            push_v1_store_bytes as f64 / (1024.0 * 1024.0)
        );

        // Push v2 (4.0 GiB with 40 MiB tail change).
        assert!(
            run_docker(&["import", v2_tar.to_str().unwrap(), &v2_ref])
                .status
                .success()
        );
        let t1 = Instant::now();
        let push_v2 = run_docker(&["push", &v2_ref]);
        let push_v2_secs = t1.elapsed().as_secs_f64();
        assert!(
            push_v2.status.success(),
            "push v2 failed ({mode_name}): {}",
            String::from_utf8_lossy(&push_v2.stderr)
        );
        let total_store_bytes = dir_size_bytes(&store_dir);
        let push_v2_delta_bytes = total_store_bytes.saturating_sub(push_v1_store_bytes);
        peak_rss_mib = peak_rss_mib.max(rss_mib());
        let xet_stats = server.package_storage.as_ref().unwrap().last_xet_stats();
        let (xet_v2_reuse_pct, xet_v2_xorbs_bytes) = if let Some(s) = xet_stats {
            let total = (s.total_chunks.max(1) as f64) * 65536.0;
            let pct = (s.reused_bytes as f64 * 100.0) / total.max(s.reused_bytes as f64 + 1.0);
            (Some(pct.min(100.0)), Some(s.xorb_bytes_written))
        } else {
            (None, None)
        };
        assert!(run_docker(&["rmi", "-f", &v2_ref]).status.success());
        eprintln!(
            "[perf][{mode_name}] docker push v2: {push_v2_secs:.2}s ({:.1} MiB/s), delta_store={:.1} MiB, total_store={:.1} MiB, rss={peak_rss_mib:.1} MiB",
            TOTAL_MIB / push_v2_secs,
            push_v2_delta_bytes as f64 / (1024.0 * 1024.0),
            total_store_bytes as f64 / (1024.0 * 1024.0),
        );

        // Pull v2 (4.0 GiB) after clearing local Docker image.
        let t2 = Instant::now();
        let pull_v2 = run_docker(&["pull", &v2_ref]);
        let pull_v2_secs = t2.elapsed().as_secs_f64();
        assert!(
            pull_v2.status.success(),
            "pull v2 failed ({mode_name}): {}",
            String::from_utf8_lossy(&pull_v2.stderr)
        );
        assert!(run_docker(&["inspect", &v2_ref]).status.success());
        peak_rss_mib = peak_rss_mib.max(rss_mib());
        assert!(run_docker(&["rmi", "-f", &v2_ref]).status.success());
        assert!(run_docker(&["logout", &host_port]).status.success());
        eprintln!(
            "[perf][{mode_name}] docker pull v2: {pull_v2_secs:.2}s ({:.1} MiB/s), rss={peak_rss_mib:.1} MiB",
            TOTAL_MIB / pull_v2_secs
        );

        results.push(ModeMetrics {
            mode: mode_name,
            push_v1_secs,
            push_v1_store_bytes,
            push_v2_secs,
            push_v2_delta_bytes,
            total_store_bytes,
            pull_v2_secs,
            xet_v2_reuse_pct,
            xet_v2_xorbs_bytes,
            peak_rss_mib,
        });

        drop(_img_guard);
        drop(_tunnel);
        server.cancellation.cancel();
        serve_task.await.unwrap();
        close(&server).await;
    }

    // Reclaim the 8 GiB tar files before Part B.
    let _ = std::fs::remove_file(&v1_tar);
    let _ = std::fs::remove_file(&v2_tar);

    // Part B: 4.0 GiB Uncompressed OCI Mid-File 40 MiB Delta Push + Pull + 64 KiB Range (Xet).
    let part_b_dir = perf_root.path().join("xet-mid-delta");
    std::fs::create_dir_all(&part_b_dir).unwrap();
    let part_b_store = part_b_dir.join("store");
    let server = perf_fixture_on_disk(&part_b_dir, true).await;
    let app = http::router(Arc::clone(&server));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let shutdown = server.cancellation.clone();
    let serve_task = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(shutdown.cancelled_owned())
            .await
            .unwrap();
    });
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let reg: RegistryRecord = client
        .post(format!("{base}/api/owners/acme/package-registries"))
        .json(&json!({
            "slug": "models",
            "ecosystem": "oci",
            "display_name": "4GB Xet Models",
            "visibility": "private"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let write_tok: CreatedRegistryToken = client
        .post(format!("{base}/api/package-registries/{}/tokens", reg.id))
        .json(&json!({ "name": "model-write", "scope": "write" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();

    let token_resp: Value = client
        .get(format!(
            "{base}/v2/token?service={addr}&scope={}",
            urlencoding::encode("repository:acme/models/ckpt:pull,push")
        ))
        .basic_auth("crab", Some(&write_tok.secret))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let bearer = token_resp["token"].as_str().unwrap().to_owned();

    let make_chunk_bytes = |offset: u64, delta_seed: u64| -> Bytes {
        let mut buf = vec![0_u8; CHUNK_MIB];
        let in_mid_delta = (TWO_GIB_BYTES..TWO_GIB_BYTES + DELTA_40MIB_BYTES).contains(&offset);
        let seed = if in_mid_delta {
            delta_seed.wrapping_add(offset / CHUNK_MIB as u64)
        } else {
            0x5555_6666_7777_8888_u64.wrapping_add(offset / CHUNK_MIB as u64)
        };
        fill_prng_bytes(&mut buf, seed);
        Bytes::from(buf)
    };
    let compute_4gb_digest = |delta_seed: u64| -> String {
        let mut sha = Sha256::new();
        let mut offset = 0_u64;
        while offset < FOUR_GIB_BYTES {
            let b = make_chunk_bytes(offset, delta_seed);
            sha.update(&b);
            offset += b.len() as u64;
        }
        format!(
            "sha256:{}",
            crate::packages::storage::hex_lower(&sha.finalize())
        )
    };
    let stream_4gb_body = |delta_seed: u64| -> reqwest::Body {
        let total_chunks = (FOUR_GIB_BYTES / CHUNK_MIB as u64) as usize;
        let stream = futures_util::stream::iter((0..total_chunks).map(move |idx| {
            let offset = (idx as u64) * (CHUNK_MIB as u64);
            Ok::<_, std::io::Error>(make_chunk_bytes(offset, delta_seed))
        }));
        reqwest::Body::wrap_stream(stream)
    };

    let v1_digest = compute_4gb_digest(0x1111_0000_2222_0000);
    let v2_digest = compute_4gb_digest(0x9999_0000_8888_0000);

    let b_t0 = Instant::now();
    client
        .post(format!(
            "{base}/v2/acme/models/ckpt/blobs/uploads/?digest={v1_digest}"
        ))
        .bearer_auth(&bearer)
        .body(stream_4gb_body(0x1111_0000_2222_0000))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let b_push_v1_secs = b_t0.elapsed().as_secs_f64();
    let b_store_v1 = dir_size_bytes(&part_b_store);
    let b_stats_v1 = server
        .package_storage
        .as_ref()
        .unwrap()
        .last_xet_stats()
        .unwrap();

    let b_t1 = Instant::now();
    client
        .post(format!(
            "{base}/v2/acme/models/ckpt/blobs/uploads/?digest={v2_digest}"
        ))
        .bearer_auth(&bearer)
        .body(stream_4gb_body(0x9999_0000_8888_0000))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let b_push_v2_secs = b_t1.elapsed().as_secs_f64();
    let b_store_total = dir_size_bytes(&part_b_store);
    let b_store_delta = b_store_total.saturating_sub(b_store_v1);
    let b_stats_v2 = server
        .package_storage
        .as_ref()
        .unwrap()
        .last_xet_stats()
        .unwrap();
    let b_reuse_pct = (b_stats_v2.reused_bytes as f64 * 100.0) / (FOUR_GIB_BYTES as f64);
    assert!(
        b_reuse_pct >= 95.0,
        "expected >= 95% Xet reuse on 40 MiB mid-file delta across 4 GiB, got {b_reuse_pct:.2}% ({b_stats_v2:?})"
    );
    assert!(
        b_store_delta < 128 * 1024 * 1024,
        "expected < 128 MiB delta physical storage, got {b_store_delta} bytes"
    );

    // Full 4.0 GiB v2 pull with streaming SHA-256 verification.
    let b_t2 = Instant::now();
    let mut pull_resp = client
        .get(format!("{base}/v2/acme/models/ckpt/blobs/{v2_digest}"))
        .bearer_auth(&bearer)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .bytes_stream();
    let mut pull_sha = Sha256::new();
    let mut pulled_bytes = 0_u64;
    while let Some(chunk) = pull_resp.next().await {
        let chunk = chunk.unwrap();
        pulled_bytes += chunk.len() as u64;
        pull_sha.update(&chunk);
    }
    let b_pull_secs = b_t2.elapsed().as_secs_f64();
    assert_eq!(pulled_bytes, FOUR_GIB_BYTES);
    assert_eq!(
        format!(
            "sha256:{}",
            crate::packages::storage::hex_lower(&pull_sha.finalize())
        ),
        v2_digest
    );

    // 64 KiB RFC 9110 Range pull right at the mutated 2.0 GiB midpoint.
    let r_t0 = Instant::now();
    let range_resp = client
        .get(format!("{base}/v2/acme/models/ckpt/blobs/{v2_digest}"))
        .bearer_auth(&bearer)
        .header(
            header::RANGE.as_str(),
            format!("bytes={TWO_GIB_BYTES}-{}", TWO_GIB_BYTES + 65535),
        )
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(range_resp.status(), reqwest::StatusCode::PARTIAL_CONTENT);
    let range_bytes = range_resp.bytes().await.unwrap();
    let b_range_ms = r_t0.elapsed().as_secs_f64() * 1000.0;
    let expected_mid = make_chunk_bytes(TWO_GIB_BYTES, 0x9999_0000_8888_0000);
    assert_eq!(range_bytes.as_ref(), &expected_mid[..65536]);

    eprintln!("\n=== 4.0 GiB OCI & Docker (Colima) Performance Benchmark ===");
    for m in &results {
        eprintln!(
            "Part A [{:<12}]: v1_push={:.2}s ({:.1} MiB/s, store={:.1} MiB) | v2_push={:.2}s ({:.1} MiB/s, delta={:.1} MiB, total={:.1} MiB, xet_reuse={:?}, xet_xorbs={:?}) | v2_pull={:.2}s ({:.1} MiB/s) | peak_rss={:.1} MiB",
            m.mode,
            m.push_v1_secs,
            TOTAL_MIB / m.push_v1_secs,
            m.push_v1_store_bytes as f64 / (1024.0 * 1024.0),
            m.push_v2_secs,
            TOTAL_MIB / m.push_v2_secs,
            m.push_v2_delta_bytes as f64 / (1024.0 * 1024.0),
            m.total_store_bytes as f64 / (1024.0 * 1024.0),
            m.xet_v2_reuse_pct.map(|p| format!("{p:.2}%")),
            m.xet_v2_xorbs_bytes
                .map(|b| format!("{:.1} MiB", b as f64 / (1024.0 * 1024.0))),
            m.pull_v2_secs,
            TOTAL_MIB / m.pull_v2_secs,
            m.peak_rss_mib
        );
    }
    eprintln!(
        "Part B [xet mid-40M ]: v1_push={b_push_v1_secs:.2}s ({:.1} MiB/s, xorbs={}, store={:.1} MiB) | v2_push={b_push_v2_secs:.2}s ({:.1} MiB/s, reuse={b_reuse_pct:.2}%, new_xorbs={}, delta_store={:.1} MiB, total={:.1} MiB) | v2_pull={b_pull_secs:.2}s ({:.1} MiB/s) | 64K_range@2G={b_range_ms:.2}ms | rss={:.1} MiB\n",
        TOTAL_MIB / b_push_v1_secs,
        b_stats_v1.new_xorbs,
        b_store_v1 as f64 / (1024.0 * 1024.0),
        TOTAL_MIB / b_push_v2_secs,
        b_stats_v2.new_xorbs,
        b_store_delta as f64 / (1024.0 * 1024.0),
        b_store_total as f64 / (1024.0 * 1024.0),
        TOTAL_MIB / b_pull_secs,
        rss_mib(),
    );

    server.cancellation.cancel();
    serve_task.await.unwrap();
    close(&server).await;
    drop(perf_root);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires docker daemon (Colima) and Docker Hub access for alpine:3.21"]
async fn live_docker_runnable_image_update_roundtrip() {
    use std::io::Write;
    use std::process::{Child, Command, Stdio};

    let server = fixture().await;
    let app = http::router(Arc::clone(&server));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let port = addr.port();
    let shutdown = server.cancellation.clone();
    let serve_task = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(shutdown.cancelled_owned())
            .await
            .unwrap();
    });

    let base = format!("http://{addr}");
    let host_port = addr.to_string();
    let client = reqwest::Client::new();

    let reg: RegistryRecord = client
        .post(format!("{base}/api/owners/acme/package-registries"))
        .json(&json!({
            "slug": "containers",
            "ecosystem": "oci",
            "display_name": "Acme Runnable Docker OCI",
            "visibility": "private"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();

    let write_tok: CreatedRegistryToken = client
        .post(format!("{base}/api/package-registries/{}/tokens", reg.id))
        .json(&json!({ "name": "runnable-write", "scope": "write" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();

    let docker_host = std::env::var("DOCKER_HOST")
        .ok()
        .filter(|v| !v.is_empty())
        .or_else(|| {
            Command::new("docker")
                .args([
                    "context",
                    "inspect",
                    "--format",
                    "{{.Endpoints.docker.Host}}",
                ])
                .output()
                .ok()
                .filter(|out| out.status.success())
                .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
                .filter(|host| !host.is_empty())
        })
        .expect("docker daemon host should be discoverable");

    struct TunnelGuard(Option<Child>);
    impl Drop for TunnelGuard {
        fn drop(&mut self) {
            if let Some(mut child) = self.0.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    let ssh_config_path = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .map(|home| home.join(".colima/_lima/colima/ssh.config"))
        .filter(|p| p.exists());
    let _tunnel = if docker_host.contains(".colima")
        && let Some(ssh_cfg) = ssh_config_path
    {
        let forward = format!("127.0.0.1:{port}:127.0.0.1:{port}");
        let child = Command::new("ssh")
            .args([
                "-F",
                ssh_cfg.to_str().unwrap(),
                "-o",
                "ControlMaster=no",
                "-o",
                "ControlPath=none",
                "-o",
                "ExitOnForwardFailure=yes",
                "-N",
                "-R",
                &forward,
                "lima-colima",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("failed to spawn Colima reverse SSH tunnel");

        let mut ready = false;
        for _ in 0..25 {
            let probe = Command::new("ssh")
                .args([
                    "-F",
                    ssh_cfg.to_str().unwrap(),
                    "-o",
                    "ControlMaster=no",
                    "-o",
                    "ControlPath=none",
                    "lima-colima",
                    &format!("nc -z 127.0.0.1 {port} >/dev/null 2>&1 || curl -s -o /dev/null http://127.0.0.1:{port}/v2/"),
                ])
                .output();
            if probe.is_ok_and(|out| out.status.success()) {
                ready = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
        assert!(ready, "Colima tunnel did not become ready on port {port}");
        TunnelGuard(Some(child))
    } else {
        TunnelGuard(None)
    };

    let tmp = tempfile::tempdir().unwrap();
    let docker_config = tmp.path().join("docker-config");
    std::fs::create_dir_all(&docker_config).unwrap();
    std::fs::write(docker_config.join("config.json"), "{}").unwrap();

    let v1_ref = format!("{host_port}/acme/containers/app:v1");
    let v2_ref = format!("{host_port}/acme/containers/app:v2");
    let latest_ref = format!("{host_port}/acme/containers/app:latest");
    let cname = format!("crab-runnable-{}", Uuid::now_v7().simple());

    struct DockerCleanup {
        docker_host: String,
        docker_config: std::path::PathBuf,
        container: String,
        refs: Vec<String>,
    }
    impl Drop for DockerCleanup {
        fn drop(&mut self) {
            let _ = Command::new("docker")
                .env("DOCKER_HOST", &self.docker_host)
                .env("DOCKER_CONFIG", &self.docker_config)
                .args(["rm", "-f", &self.container])
                .output();
            let mut cmd = Command::new("docker");
            cmd.env("DOCKER_HOST", &self.docker_host)
                .env("DOCKER_CONFIG", &self.docker_config)
                .args(["rmi", "-f"]);
            for r in &self.refs {
                cmd.arg(r);
            }
            let _ = cmd.output();
        }
    }
    let _cleanup = DockerCleanup {
        docker_host: docker_host.clone(),
        docker_config: docker_config.clone(),
        container: cname.clone(),
        refs: vec![
            "alpine:3.21".into(),
            v1_ref.clone(),
            v2_ref.clone(),
            latest_ref.clone(),
        ],
    };

    let run_docker = |args: &[&str]| -> std::process::Output {
        Command::new("docker")
            .env("DOCKER_HOST", &docker_host)
            .env("DOCKER_CONFIG", &docker_config)
            .args(args)
            .output()
            .expect("docker binary must execute")
    };
    let mut login_child = Command::new("docker")
        .env("DOCKER_HOST", &docker_host)
        .env("DOCKER_CONFIG", &docker_config)
        .args(["login", &host_port, "-u", "crab", "--password-stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    login_child
        .stdin
        .take()
        .unwrap()
        .write_all(format!("{}\n", write_tok.secret).as_bytes())
        .unwrap();
    let login_out = login_child.wait_with_output().unwrap();
    assert!(
        login_out.status.success(),
        "docker login failed: {}",
        String::from_utf8_lossy(&login_out.stderr)
    );

    // 1. Seed a real runnable Alpine Linux image into Crab registry as :v1.
    let hub_pull = run_docker(&["pull", "alpine:3.21"]);
    assert!(
        hub_pull.status.success(),
        "docker pull alpine:3.21 failed: {}",
        String::from_utf8_lossy(&hub_pull.stderr)
    );
    assert!(
        run_docker(&["tag", "alpine:3.21", &v1_ref])
            .status
            .success()
    );
    let push_v1 = run_docker(&["push", &v1_ref]);
    assert!(
        push_v1.status.success(),
        "docker push :v1 failed: {}",
        String::from_utf8_lossy(&push_v1.stderr)
    );

    // 2. Clean local images, pull :v1 from Crab registry, and start it (`docker run`).
    assert!(
        run_docker(&["rmi", "-f", "alpine:3.21", &v1_ref])
            .status
            .success()
    );
    let pull_v1 = run_docker(&["pull", &v1_ref]);
    assert!(
        pull_v1.status.success(),
        "docker pull :v1 failed: {}",
        String::from_utf8_lossy(&pull_v1.stderr)
    );
    let run_v1 = run_docker(&["run", "--rm", &v1_ref, "cat", "/etc/alpine-release"]);
    assert!(
        run_v1.status.success(),
        "docker run :v1 failed: {}",
        String::from_utf8_lossy(&run_v1.stderr)
    );
    let v1_release = String::from_utf8_lossy(&run_v1.stdout).trim().to_owned();
    assert!(
        v1_release.starts_with("3.21."),
        "expected Alpine 3.21.x release, got {v1_release:?}"
    );

    // 3. Start :v1 container, mutate rootfs (>16 MiB layer to exercise Xet), `docker commit` -> :v2, and push back.
    let mutate_run = run_docker(&[
        "run",
        "--name",
        &cname,
        &v1_ref,
        "sh",
        "-c",
        "echo v2-committed > /app-version.txt && dd if=/dev/urandom of=/data.bin bs=1048576 count=20 status=none",
    ]);
    assert!(
        mutate_run.status.success(),
        "mutating docker run failed: {}",
        String::from_utf8_lossy(&mutate_run.stderr)
    );
    let commit_out = run_docker(&[
        "commit",
        "--change",
        r#"CMD ["sh", "-c", "echo $(cat /app-version.txt):$(wc -c < /data.bin)"]"#,
        &cname,
        &v2_ref,
    ]);
    assert!(
        commit_out.status.success(),
        "docker commit failed: {}",
        String::from_utf8_lossy(&commit_out.stderr)
    );
    assert!(run_docker(&["rm", "-f", &cname]).status.success());

    let push_v2 = run_docker(&["push", &v2_ref]);
    assert!(
        push_v2.status.success(),
        "docker push :v2 failed: {}",
        String::from_utf8_lossy(&push_v2.stderr)
    );
    assert!(
        server
            .package_storage
            .as_ref()
            .unwrap()
            .last_xet_stats()
            .is_some(),
        "expected >16 MiB committed layer to be ingested via Xet"
    );

    // 4. Clean local images, pull :v2 from Crab registry, and start it (`docker run`) verifying updated output.
    assert!(
        run_docker(&["rmi", "-f", &v1_ref, &v2_ref])
            .status
            .success()
    );
    let pull_v2 = run_docker(&["pull", &v2_ref]);
    assert!(
        pull_v2.status.success(),
        "docker pull :v2 failed: {}",
        String::from_utf8_lossy(&pull_v2.stderr)
    );
    let run_v2 = run_docker(&["run", "--rm", &v2_ref]);
    assert!(
        run_v2.status.success(),
        "docker run :v2 failed: {}",
        String::from_utf8_lossy(&run_v2.stderr)
    );
    let v2_out = String::from_utf8_lossy(&run_v2.stdout).trim().to_owned();
    assert_eq!(v2_out, "v2-committed:20971520");

    // 5. Update further via `docker build` (`FROM <crab-registry>/acme/containers/app:v2`), push :latest, clean pull & run.
    let build_ctx = tmp.path().join("build-ctx");
    std::fs::create_dir_all(&build_ctx).unwrap();
    std::fs::write(
        build_ctx.join("Dockerfile"),
        format!(
            "FROM {v2_ref}\n\
             RUN echo \"v3-built\" > /app-version.txt\n\
             ENV CRAB_STAGE=verified\n\
             CMD [\"sh\", \"-c\", \"echo $(cat /app-version.txt):$(wc -c < /data.bin):$CRAB_STAGE\"]\n"
        ),
    )
    .unwrap();
    let build_out = run_docker(&["build", "-t", &latest_ref, build_ctx.to_str().unwrap()]);
    assert!(
        build_out.status.success(),
        "docker build failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&build_out.stdout),
        String::from_utf8_lossy(&build_out.stderr)
    );
    let push_latest = run_docker(&["push", &latest_ref]);
    assert!(
        push_latest.status.success(),
        "docker push :latest failed: {}",
        String::from_utf8_lossy(&push_latest.stderr)
    );

    assert!(
        run_docker(&["rmi", "-f", &v2_ref, &latest_ref])
            .status
            .success()
    );
    let pull_latest = run_docker(&["pull", &latest_ref]);
    assert!(
        pull_latest.status.success(),
        "docker pull :latest failed: {}",
        String::from_utf8_lossy(&pull_latest.stderr)
    );
    let run_latest = run_docker(&["run", "--rm", &latest_ref]);
    assert!(
        run_latest.status.success(),
        "docker run :latest failed: {}",
        String::from_utf8_lossy(&run_latest.stderr)
    );
    let latest_out = String::from_utf8_lossy(&run_latest.stdout)
        .trim()
        .to_owned();
    assert_eq!(latest_out, "v3-built:20971520:verified");

    assert!(run_docker(&["logout", &host_port]).status.success());

    drop(_cleanup);
    drop(_tunnel);
    server.cancellation.cancel();
    serve_task.await.unwrap();
    close(&server).await;
}

fn granted_actions(jwt: &str) -> Value {
    let payload = jwt.split('.').nth(1).unwrap();
    let claims: Value = serde_json::from_slice(
        &base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(payload)
            .unwrap(),
    )
    .unwrap();
    claims["access"][0]["actions"].clone()
}

#[tokio::test(flavor = "multi_thread")]
async fn token_wildcard_scope_grants_only_held_actions() {
    let server = fixture().await;
    let app = http::router(Arc::clone(&server));
    let registry =
        create_test_registry(&app, "acme", "containers", RegistryVisibility::Private).await;
    let admin_tok = create_test_token(&app, registry.id, "admin", TokenScope::Admin).await;
    let write_tok = create_test_token(&app, registry.id, "push", TokenScope::Write).await;
    let read_tok = create_test_token(&app, registry.id, "pull", TokenScope::Read).await;
    // containers/image (skopeo, podman) requests "*" to delete images.
    let scope = ["repository:acme/containers/app:*"];

    let admin = exchange_bearer(&app, &admin_tok.secret, &scope).await;
    let write = exchange_bearer(&app, &write_tok.secret, &scope).await;
    let read = exchange_bearer(&app, &read_tok.secret, &scope).await;
    assert_eq!(
        [&admin, &write, &read].map(|jwt| granted_actions(jwt)),
        [
            json!(["pull", "push", "delete"]),
            json!(["pull", "push"]),
            json!(["pull"])
        ]
    );
    close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn unknown_and_unreadable_repositories_answer_alike() {
    let server = fixture().await;
    let app = http::router(Arc::clone(&server));
    create_test_registry(&app, "acme", "private", RegistryVisibility::Private).await;
    create_test_registry(&app, "acme", "open", RegistryVisibility::Public).await;
    let other = create_test_registry(&app, "acme", "other", RegistryVisibility::Private).await;
    let foreign = create_test_token(&app, other.id, "pull", TokenScope::Read).await;
    // Anonymous pull tokens are issued for public repositories only.
    let anonymous: Value = json_body(
        app.clone()
            .oneshot(
                Request::builder()
                    .uri("/v2/token?service=localhost%3A8788&scope=repository:acme/open/app:pull")
                    .header("host", "localhost:8788")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    let anonymous = format!("Bearer {}", anonymous["token"].as_str().unwrap());
    let probe = |registry: &str, credential: Option<String>| {
        let mut request = Request::builder()
            .uri(format!("/v2/acme/{registry}/app/manifests/latest"))
            .header("host", "localhost:8788");
        if let Some(credential) = credential {
            request = request.header(header::AUTHORIZATION, credential);
        }
        app.clone().oneshot(request.body(Body::empty()).unwrap())
    };

    let mut statuses = Vec::new();
    for credential in [None, Some(anonymous), Some(basic_auth(&foreign.secret))] {
        statuses.push([
            probe("private", credential.clone()).await.unwrap().status(),
            probe("missing", credential).await.unwrap().status(),
        ]);
    }
    assert_eq!(
        statuses,
        [
            [StatusCode::UNAUTHORIZED; 2],
            [StatusCode::UNAUTHORIZED; 2],
            [StatusCode::NOT_FOUND; 2]
        ]
    );
    close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn token_endpoint_rejects_more_scopes_than_clients_send() {
    let server = fixture().await;
    let app = http::router(Arc::clone(&server));
    let registry =
        create_test_registry(&app, "acme", "containers", RegistryVisibility::Private).await;
    let token = create_test_token(&app, registry.id, "pull", TokenScope::Read).await;
    let scopes: String = (0..33)
        .map(|n| format!("&scope=repository:acme/containers/app{n}:pull"))
        .collect();

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/v2/token?service=localhost%3A8788{scopes}"))
                .header("host", "localhost:8788")
                .header(header::AUTHORIZATION, basic_auth(&token.secret))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    close(&server).await;
}

#[tokio::test]
async fn revoked_personal_token_stops_its_bearer_token() {
    use crate::tests::http::{Harness, organizations::bootstrap};
    let h = Harness::with_ci_key("packages").await;
    let cookie = h.login().await;
    h.choose_username(&cookie, "alice").await;
    let (organization, _, _) = bootstrap(&h).await;
    let owner = format!("eng-{}", organization.simple());
    let cookie = h.login().await;
    let registry = h
        .write(
            reqwest::Method::POST,
            &format!("/api/owners/{owner}/package-registries"),
            &cookie,
            json!({"slug": "containers", "ecosystem": "oci", "display_name": "Containers",
                "description": "", "visibility": RegistryVisibility::Private}),
        )
        .await;
    assert_eq!(registry.status(), StatusCode::CREATED);
    let session = h.json("/api/session", &cookie).await;
    let issued: Value = h
        .write(
            reqwest::Method::POST,
            "/api/personal-access-tokens",
            &cookie,
            json!({"name": "docker", "scopes": ["repo"], "expires_in_days": 7,
                "request_id": Uuid::now_v7(), "expected_sign_in_id": session["sign_in_id"]}),
        )
        .await
        .json()
        .await
        .unwrap();
    let repo = format!("{owner}/containers/app");
    let reply: Value = h
        .http
        .get(format!(
            "{}/v2/token?scope=repository:{repo}:pull",
            h.origin
        ))
        .basic_auth("alice", issued["credential"]["token"].as_str())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let probe = || {
        h.http
            .get(format!(
                "{}/v2/{repo}/blobs/sha256:{}",
                h.origin,
                "0".repeat(64)
            ))
            .bearer_auth(reply["token"].as_str().unwrap())
            .send()
    };
    let before = probe().await.unwrap().status();
    let pat = issued["credential"]["id"].as_str().unwrap();
    let revoked = h
        .write(
            reqwest::Method::DELETE,
            &format!("/api/personal-access-tokens/{pat}"),
            &cookie,
            json!({}),
        )
        .await;
    assert_eq!(revoked.status(), StatusCode::NO_CONTENT);

    // The bearer token is still unexpired, but its credential is gone.
    let after = probe().await.unwrap().status();
    assert_eq!(
        (before, after),
        (StatusCode::NOT_FOUND, StatusCode::UNAUTHORIZED)
    );
    h.close().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires isolated loopback RustFS"]
async fn rustfs_registry_concurrent_tenants_publish_xet_layers_and_read_ranges() {
    use futures_util::{StreamExt, stream};
    use std::time::Instant;
    let mut server = fixture().await;
    let store = crate::tests::http::rustfs_store("oci-ranges");
    Arc::get_mut(&mut server).unwrap().package_storage = Some(
        crate::packages::PackageStorageRoot::new(store, "registry".into()),
    );
    let app = http::router(server.clone());
    let publish = |owner: &'static str, seed| {
        let app = &app;
        async move {
            let registry =
                create_test_registry(app, owner, "models", RegistryVisibility::Private).await;
            let token = create_test_token(app, registry.id, "publisher", TokenScope::Write).await;
            let repo = format!("{owner}/models/model");
            let scope = format!("repository:{repo}:pull,push");
            let jwt = exchange_bearer(app, &token.secret, &[&scope]).await;
            let mut layer = vec![0; 17 * 1024 * 1024];
            fill_prng_bytes(&mut layer, seed);
            let digest = push_blob_monolithic(app, &jwt, &repo, &layer).await;
            (format!("/v2/{repo}/blobs/{digest}"), jwt, layer)
        }
    };
    let started = Instant::now();
    let (one, two) = tokio::join!(publish("acme", 123), publish("beta", 456));
    eprintln!("two 17 MiB OCI publications {:?}", started.elapsed());
    let layers = [one, two];
    let storage = server.package_storage.as_ref().unwrap();
    assert!(storage.last_xet_stats().is_some());
    storage.clear_xet_caches().await;
    for pass in ["cold", "warm"] {
        let mut times = stream::iter(0..32)
            .map(|i| {
                let app = app.clone();
                let (uri, bearer, layer) = &layers[i % 2];
                async move {
                    let start = Instant::now();
                    let from = (i / 2) * 1024 * 1024 + 123;
                    let end = from + 65536;
                    let response = app
                        .oneshot(
                            Request::builder()
                                .uri(uri)
                                .header("host", "localhost:8788")
                                .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
                                .header(header::RANGE, format!("bytes={from}-{}", end - 1))
                                .body(Body::empty())
                                .unwrap(),
                        )
                        .await
                        .unwrap();
                    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
                    assert_eq!(bytes_body(response).await.as_slice(), &layer[from..end]);
                    start.elapsed()
                }
            })
            .buffer_unordered(8)
            .collect::<Vec<_>>()
            .await;
        times.sort_unstable();
        eprintln!(
            "RustFS {pass} 32 ranges, p50 {:?}, p95 {:?}, max {:?}",
            times[15], times[30], times[31]
        );
    }
    close(&server).await;
}
