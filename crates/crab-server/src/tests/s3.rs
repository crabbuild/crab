//! S3 access keys and the SigV4 requests AWS SDKs sign with them, for the
//! S3 listener's and the Iceberg catalog's suites.

use axum::http::StatusCode;
use hmac::{Hmac, Mac};
use reqwest::Method;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use super::http::Harness;

pub(crate) struct Key {
    pub(crate) id: String,
    pub(crate) secret: String,
}

/// An S3 listener for one harness, stopped when dropped.
pub(crate) struct Listener {
    pub(crate) endpoint: String,
    stop: CancellationToken,
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

pub(crate) async fn serve(h: &Harness) -> Listener {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let stop = CancellationToken::new();
    tokio::spawn(crate::s3::serve(
        h.server.clone(),
        listener,
        stop.clone().cancelled_owned(),
    ));
    Listener { endpoint, stop }
}

pub(crate) async fn create_key(h: &Harness, cookie: &str, scope: &str) -> Key {
    let session = h.json("/api/session", cookie).await;
    let response = h
        .write(
            Method::POST,
            "/api/s3-access-keys",
            cookie,
            json!({"name": "S3 client", "scope": scope, "expires_in_days": 7, "request_id":uuid::Uuid::now_v7(), "expected_sign_in_id":session["sign_in_id"]}),
        )
        .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let result: Value = response.json().await.unwrap();
    assert_eq!(result["state"], "issued");
    let created = &result["credential"];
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

fn encode_with(value: &str, keep: &[u8]) -> String {
    value
        .bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                char::from(byte).to_string()
            }
            byte if keep.contains(&byte) => char::from(byte).to_string(),
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

/// A SigV4 header-signed request, as AWS SDKs send one to S3.
pub(crate) fn signed(
    h: &Harness,
    method: Method,
    url: &str,
    body: &[u8],
    key: &Key,
) -> reqwest::RequestBuilder {
    signed_with(h, method, url, body, key, &[])
}

/// A signed S3 request that also signs `headers`, such as
/// `x-amz-copy-source`.
pub(crate) fn signed_with(
    h: &Harness,
    method: Method,
    url: &str,
    body: &[u8],
    key: &Key,
    headers: &[(&str, &str)],
) -> reqwest::RequestBuilder {
    signed_client(&h.http, "s3", method, url, body, key, headers)
}

/// A request signed for another service, such as `execute-api`, as the
/// generic AWS signers do: they encode the path once more than S3's.
pub(crate) fn signed_for(
    h: &Harness,
    service: &str,
    method: Method,
    url: &str,
    body: &[u8],
    key: &Key,
) -> reqwest::RequestBuilder {
    signed_client(&h.http, service, method, url, body, key, &[])
}

pub(crate) fn signed_client(
    client: &reqwest::Client,
    service: &str,
    method: Method,
    url: &str,
    body: &[u8],
    key: &Key,
    headers: &[(&str, &str)],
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
        .map(|(name, value)| format!("{}={}", encode_with(&name, b""), encode_with(&value, b"")))
        .collect();
    query.sort();
    let mut signed: Vec<(String, String)> = vec![
        ("host".into(), host),
        ("x-amz-content-sha256".into(), payload.clone()),
        ("x-amz-date".into(), amz_date.clone()),
    ];
    signed.extend(
        headers
            .iter()
            .map(|(name, value)| (name.to_ascii_lowercase(), (*value).to_owned())),
    );
    signed.sort();
    let signed_headers = signed
        .iter()
        .map(|(name, _)| name.as_str())
        .collect::<Vec<_>>()
        .join(";");
    let canonical_headers: String = signed
        .iter()
        .map(|(name, value)| format!("{name}:{value}\n"))
        .collect();
    let path = match service {
        "s3" => url.path().to_owned(),
        _ => encode_with(url.path(), b"/"),
    };
    let canonical = format!(
        "{method}\n{path}\n{}\n{canonical_headers}\n{signed_headers}\n{payload}",
        query.join("&"),
    );
    let scope = format!("{date}/us-east-1/{service}/aws4_request");
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
        hex(&Sha256::digest(canonical.as_bytes()))
    );
    let signing_key = ["us-east-1", service, "aws4_request"].iter().fold(
        hmac(format!("AWS4{}", key.secret).as_bytes(), &date),
        |key, part| hmac(&key, part),
    );
    let signature = hex(&hmac(&signing_key, &string_to_sign));
    let mut request = client
        .request(method, url.as_str())
        .header("x-amz-date", amz_date)
        .header("x-amz-content-sha256", payload);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    request
        .header(
            "authorization",
            format!(
                "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={signature}",
                key.id
            ),
        )
        .body(body.to_vec())
}

/// The text of the first `<tag>` element in an S3 XML response.
pub(crate) fn xml_value(body: &str, tag: &str) -> String {
    let open = format!("<{tag}>");
    let start = body
        .find(&open)
        .unwrap_or_else(|| panic!("{tag} in {body}"))
        + open.len();
    let end = body[start..].find(&format!("</{tag}>")).unwrap() + start;
    body[start..end].replace("&quot;", "\"")
}

pub(crate) async fn text(request: reqwest::RequestBuilder) -> (StatusCode, String) {
    let response = request.send().await.unwrap();
    let status = response.status();
    (status, response.text().await.unwrap())
}
