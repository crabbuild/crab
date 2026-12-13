use super::*;
use object_store::{ClientOptions, ObjectStoreExt};
use std::io::Write as _;
use std::time::Duration;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

fn s3_builder(endpoint: &str, credential: &str) -> AmazonS3Builder {
    AmazonS3Builder::new()
        .with_bucket_name("same-bucket")
        .with_region("us-east-1")
        .with_access_key_id(credential)
        .with_secret_access_key(credential)
        .with_token(credential)
        .with_endpoint(endpoint)
        .with_client_options(ClientOptions::new().with_allow_http(true))
}

#[test]
fn r2_cdn_origin_pins_account_jurisdiction_and_path_style() {
    let endpoint = "https://0123456789abcdef0123456789abcdef.eu.r2.cloudflarestorage.com";
    let builder = s3_builder(endpoint, "fixture").with_region("auto");
    assert_eq!(
        s3_cdn_origin(&builder, "same-bucket").unwrap(),
        Some(format!("{endpoint}/same-bucket"))
    );
    for builder in [
        builder.clone().with_virtual_hosted_style_request(true),
        builder.clone().with_endpoint(format!("{endpoint}/proxy")),
        builder.with_endpoint(format!("{endpoint}.example.com")),
    ] {
        assert!(s3_cdn_origin(&builder, "same-bucket").unwrap().is_none());
    }
}

#[test]
fn s3_target_uses_effective_endpoint_and_ignores_credential_rotation() {
    let original = s3_builder("https://first.example", "old");
    let rotated = s3_builder("https://first.example", "new");
    let other = s3_builder("https://second.example", "old");
    let specific = other
        .clone()
        .with_config(AmazonS3ConfigKey::S3Endpoint, "https://first.example");
    let original = s3(&original, "same-bucket").unwrap();
    assert_eq!(original, s3(&rotated, "same-bucket").unwrap());
    assert_eq!(original, s3(&specific, "same-bucket").unwrap());
    assert_ne!(original, s3(&other, "same-bucket").unwrap());
}

#[test]
fn azure_target_binds_account_endpoint_and_not_bearer_token() {
    let builder = MicrosoftAzureBuilder::new()
        .with_account("first-account")
        .with_container_name("same-container")
        .with_bearer_token_authorization("old");
    let original = azure(&builder, "same-container").unwrap();
    let rotated = builder.clone().with_bearer_token_authorization("new");
    assert_eq!(original, azure(&rotated, "same-container").unwrap());
    for changed in [
        builder.clone().with_account("second-account"),
        builder.with_endpoint("https://second.example".to_owned()),
    ] {
        assert_ne!(original, azure(&changed, "same-container").unwrap());
    }
}

#[test]
fn gcs_endpoint_errors_do_not_echo_invalid_credential_values() {
    for key in [
        "\"private-token\"",
        "[\"private-token\"]",
        "{\"gcs_base_url\":[\"private-token\"]}",
        "{\"gcs_base_url\":\"https://private-token@store.example\"}",
    ] {
        let builder =
            GoogleCloudStorageBuilder::new().with_config(GoogleConfigKey::ServiceAccountKey, key);
        let error = gcs(builder, "same-bucket").unwrap_err();
        assert!(!format!("{error:?}").contains("private-token"));
    }
}

async fn object_endpoint() -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        tokio::time::timeout(Duration::from_secs(10), async {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                assert!(request.len() < 16 * 1024);
                request.push(stream.read_u8().await.unwrap());
            }
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nETag: \"same\"\r\nLast-Modified: Wed, 02 Sep 2026 00:00:00 GMT\r\nConnection: close\r\n\r\nbytes").await.unwrap();
        }).await.unwrap();
    });
    (endpoint, task)
}

#[tokio::test]
async fn azure_sas_signature_is_encoded_once_on_the_wire() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let request = tokio::spawn(async move {
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut headers = Vec::new();
            loop {
                let byte = stream.read_u8().await.unwrap();
                headers.push(byte);
                if headers.ends_with(b"\r\n\r\n") {
                    break;
                }
                assert!(headers.len() < 16 * 1024);
            }
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nETag: \"same\"\r\nLast-Modified: Wed, 02 Sep 2026 00:00:00 GMT\r\nConnection: close\r\n\r\nbytes").await.unwrap();
            String::from_utf8(headers).unwrap()
        }).await.unwrap()
    });
    let store = super::super::build_explicit_store(
        "container",
        super::super::ObjectStoreCredentials::Azure {
            account: "account".to_owned(),
            token: super::super::AzureAuthorization::Sas(
                "?sv=2025-01-05&sp=r&sig=abc%2Bdef%2Fghi%3D".to_owned(),
            ),
        },
        Some(&endpoint),
        true,
    )
    .unwrap();
    store
        .inner()
        .get(&object_store::path::Path::from("object"))
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    let request = request.await.unwrap();
    let target = request
        .lines()
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap();
    let url = url::Url::parse(&format!("http://localhost{target}")).unwrap();
    let signature = url.query_pairs().find(|(key, _)| key == "sig").unwrap().1;
    assert_eq!(signature, "abc+def/ghi=");
}

#[tokio::test]
async fn independent_endpoints_with_identical_objects_have_different_targets() {
    let (first, first_task) = object_endpoint().await;
    let (second, second_task) = object_endpoint().await;
    let mut proofs = Vec::new();
    for endpoint in [first, second] {
        let builder = s3_builder("http://127.0.0.1:1", "fixture")
            .with_config(AmazonS3ConfigKey::S3Endpoint, endpoint);
        let built =
            super::super::build_s3_object_store("same-bucket", builder, None, None, false).unwrap();
        let body = built
            .inner
            .get(&object_store::path::Path::from("manifest"))
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap();
        proofs.push((body, built.target_identity));
    }
    first_task.await.unwrap();
    second_task.await.unwrap();
    assert_eq!(proofs[0].0, proofs[1].0);
    assert_ne!(proofs[0].1, proofs[1].1);
}

#[tokio::test]
async fn gcs_credential_file_rotation_cannot_redirect_captured_target() {
    let (endpoint, task) = object_endpoint().await;
    let mut credentials = tempfile::NamedTempFile::new().unwrap();
    let key = serde_json::json!({
        "private_key": "unused", "private_key_id": "fixture",
        "client_email": "fixture@example.invalid", "disable_oauth": true,
        "gcs_base_url": endpoint,
    });
    write!(credentials, "{key}").unwrap();
    let builder = GoogleCloudStorageBuilder::new()
        .with_bucket_name("same-bucket")
        .with_service_account_path(credentials.path().to_str().unwrap())
        .with_client_options(ClientOptions::new().with_allow_http(true));
    let (builder, captured) = gcs(builder, "same-bucket").unwrap();
    let mut replacement = key;
    replacement["gcs_base_url"] = "http://127.0.0.1:1".into();
    std::fs::write(credentials.path(), replacement.to_string()).unwrap();
    let store = builder.build().unwrap();
    let body = store
        .get(&object_store::path::Path::from("manifest"))
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    task.await.unwrap();
    let explicit = GoogleCloudStorageBuilder::new().with_base_url(&endpoint);
    assert_eq!(
        (body.as_ref(), captured),
        (b"bytes".as_slice(), gcs(explicit, "same-bucket").unwrap().1)
    );
}
