//! The S3 surface through a real listener, with SigV4-signed requests.

use axum::http::StatusCode;
use hmac::{Hmac, Mac};
use reqwest::Method;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use crate::test_support::http::Harness;

#[cfg(unix)]
mod aws;

struct Key {
    id: String,
    secret: String,
}

/// An S3 listener for one harness, stopped when dropped.
struct Listener {
    endpoint: String,
    stop: CancellationToken,
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

async fn serve(h: &Harness) -> Listener {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let stop = CancellationToken::new();
    tokio::spawn(super::serve(
        h.server.clone(),
        listener,
        stop.clone().cancelled_owned(),
    ));
    Listener { endpoint, stop }
}

async fn create_key(h: &Harness, cookie: &str, scope: &str) -> Key {
    let response = h
        .write(
            Method::POST,
            "/api/s3-access-keys",
            cookie,
            json!({"name": "S3 client", "scope": scope, "expires_in_days": 7}),
        )
        .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let created: Value = response.json().await.unwrap();
    Key {
        id: created["access_key_id"].as_str().unwrap().to_owned(),
        secret: created["secret_access_key"].as_str().unwrap().to_owned(),
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn hmac(key: &[u8], data: &str) -> Vec<u8> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).unwrap();
    mac.update(data.as_bytes());
    mac.finalize().into_bytes().to_vec()
}

fn encode(value: &str) -> String {
    value
        .bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                char::from(byte).to_string()
            }
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

/// A SigV4 header-signed request, as AWS SDKs send one.
fn signed(
    h: &Harness,
    method: Method,
    url: &str,
    body: &[u8],
    key: &Key,
) -> reqwest::RequestBuilder {
    let url = url::Url::parse(url).unwrap();
    let now = time::OffsetDateTime::now_utc();
    let date = format!(
        "{:04}{:02}{:02}",
        now.year(),
        u8::from(now.month()),
        now.day()
    );
    let amz_date = format!(
        "{date}T{:02}{:02}{:02}Z",
        now.hour(),
        now.minute(),
        now.second()
    );
    let payload = hex(&Sha256::digest(body));
    let host = format!("{}:{}", url.host_str().unwrap(), url.port().unwrap());
    let mut query: Vec<_> = url
        .query_pairs()
        .map(|(name, value)| format!("{}={}", encode(&name), encode(&value)))
        .collect();
    query.sort();
    let signed_headers = "host;x-amz-content-sha256;x-amz-date";
    let canonical = format!(
        "{method}\n{}\n{}\nhost:{host}\nx-amz-content-sha256:{payload}\nx-amz-date:{amz_date}\n\n{signed_headers}\n{payload}",
        url.path(),
        query.join("&"),
    );
    let scope = format!("{date}/us-east-1/s3/aws4_request");
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
        hex(&Sha256::digest(canonical.as_bytes()))
    );
    let signing_key = ["us-east-1", "s3", "aws4_request"].iter().fold(
        hmac(format!("AWS4{}", key.secret).as_bytes(), &date),
        |key, part| hmac(&key, part),
    );
    let signature = hex(&hmac(&signing_key, &string_to_sign));
    h.http
        .request(method, url.as_str())
        .header("x-amz-date", amz_date)
        .header("x-amz-content-sha256", payload)
        .header(
            "authorization",
            format!(
                "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={signature}",
                key.id
            ),
        )
        .body(body.to_vec())
}

async fn text(request: reqwest::RequestBuilder) -> (StatusCode, String) {
    let response = request.send().await.unwrap();
    let status = response.status();
    (status, response.text().await.unwrap())
}

#[tokio::test(flavor = "multi_thread")]
async fn access_keys_sign_for_their_account_until_revoked() {
    let h = Harness::with_ci_key("s3").await;
    let alice = h.login().await;
    let key = create_key(&h, &alice, "read").await;
    assert!(key.id.starts_with("CRAB") && key.id.len() == 36);
    assert_eq!(key.secret.len(), 40);

    // Listings name each key once and never its secret.
    let listed = h.json("/api/s3-access-keys", &alice).await;
    assert_eq!(listed["keys"][0]["access_key_id"], key.id.as_str());
    assert_eq!(listed["region"], "us-east-1");
    assert!(!listed.to_string().contains(&key.secret));

    let s3 = serve(&h).await;
    let root = format!("{}/", s3.endpoint);
    let (status, body) = text(signed(&h, Method::GET, &root, b"", &key)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("<Name>team</Name>"), "{body}");

    let forged = Key {
        id: key.id.clone(),
        secret: "0".repeat(40),
    };
    let (status, body) = text(signed(&h, Method::GET, &root, b"", &forged)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(body.contains("SignatureDoesNotMatch"), "{body}");

    let (status, body) = text(h.http.get(&root)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(body.contains("AccessDenied"), "{body}");

    let revoked = h
        .write(
            Method::DELETE,
            &format!("/api/s3-access-keys/{}", key.id),
            &alice,
            json!({}),
        )
        .await;
    assert_eq!(revoked.status(), StatusCode::NO_CONTENT);
    let (status, body) = text(signed(&h, Method::GET, &root, b"", &key)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(body.contains("InvalidAccessKeyId"), "{body}");
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn writes_publish_commits_that_reads_and_listings_follow() {
    let h = Harness::with_ci_key("s3").await;
    let alice = h.login().await;
    let writer = create_key(&h, &alice, "write").await;
    let reader = create_key(&h, &alice, "read").await;
    let s3 = serve(&h).await;
    let object = format!("{}/team/private/data/docs/hello.txt", s3.endpoint);
    let content = b"hello from s3\n";
    let oid = crab_remote::objects::object_id(gix_object::Kind::Blob, content).unwrap();

    // The first write creates the branch with a root commit.
    let response = signed(&h, Method::PUT, &object, content, &writer)
        .send()
        .await
        .unwrap();
    let etag = response.headers().get("etag").cloned();
    let status = response.status();
    let body = response.text().await.unwrap();
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(etag.unwrap(), format!("\"{oid}\"").as_str());

    let response = signed(&h, Method::GET, &object, b"", &reader)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["etag"], format!("\"{oid}\"").as_str());
    assert!(response.headers().contains_key("last-modified"));
    assert_eq!(response.bytes().await.unwrap().as_ref(), content);

    let response = signed(&h, Method::GET, &object, b"", &reader)
        .header("range", "bytes=0-4")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(response.headers()["content-range"], "bytes 0-4/14");
    assert_eq!(response.bytes().await.unwrap().as_ref(), b"hello");

    for (query, expected) in [
        ("", "<Prefix>private/</Prefix>"),
        ("prefix=private/", "<Prefix>private/data/</Prefix>"),
        (
            "prefix=private/data/&delimiter=/",
            "<Prefix>private/data/docs/</Prefix>",
        ),
        (
            "prefix=private/data/",
            "<Key>private/data/docs/hello.txt</Key>",
        ),
        ("prefix=private/data/", "<Size>14</Size>"),
    ] {
        let url = format!("{}/team?list-type=2&{query}", s3.endpoint);
        let (status, body) = text(signed(&h, Method::GET, &url, b"", &reader)).await;
        assert_eq!(status, StatusCode::OK, "{query}: {body}");
        assert!(body.contains(expected), "{query}: {body}");
    }

    // Conditional creates fail on an existing key; read keys never write.
    let (status, _) =
        text(signed(&h, Method::PUT, &object, b"replaced", &writer).header("if-none-match", "*"))
            .await;
    assert_eq!(status, StatusCode::PRECONDITION_FAILED);
    let (status, body) = text(signed(&h, Method::PUT, &object, b"replaced", &reader)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    let (status, body) = text(signed(&h, Method::DELETE, &object, b"", &writer)).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (status, body) = text(signed(&h, Method::GET, &object, b"", &reader)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(body.contains("NoSuchKey"), "{body}");
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn protected_branches_refuse_direct_s3_writes() {
    let h = Harness::with_ci_key("s3").await;
    let alice = h.login().await;
    let writer = create_key(&h, &alice, "write").await;
    let s3 = serve(&h).await;
    let readme = format!("{}/team/private/main/README.md", s3.endpoint);
    // The fixture protects main with required reviews. Creating the branch
    // is a push like any other; changing it afterwards needs a pull request.
    let (status, body) = text(signed(&h, Method::PUT, &readme, b"first\n", &writer)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = text(signed(&h, Method::PUT, &readme, b"second\n", &writer)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(body.contains("protected"), "{body}");
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn members_without_write_access_cannot_publish() {
    let h = Harness::with_ci_key("s3").await;
    let _alice = h.login().await;
    *h.provider.mode.lock().await = "member".into();
    let bob = h.login().await;
    let key = create_key(&h, &bob, "write").await;
    let s3 = serve(&h).await;
    let object = format!("{}/team/private/main/notes.txt", s3.endpoint);
    let (status, body) = text(signed(&h, Method::PUT, &object, b"notes", &key)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(body.contains("AccessDenied"), "{body}");
    h.close().await;
}
