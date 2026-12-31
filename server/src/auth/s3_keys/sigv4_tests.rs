use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, Uri};

use super::*;

const SECRET: &str = "0123456789abcdef0123456789abcdef01234567";
const SIGNED_AT: &str = "20261207T041348Z";

/// A request PyIceberg's SigV4 adapter signed with botocore 1.42.70.
struct Vector {
    method: Method,
    target: &'static str,
    body: &'static [u8],
    headers: Vec<(&'static str, &'static str)>,
}

fn common(length: &'static str) -> Vec<(&'static str, &'static str)> {
    vec![
        ("content-type", "application/json"),
        ("x-client-version", "0.14.0"),
        ("accept-encoding", "gzip, deflate"),
        ("accept", "*/*"),
        ("user-agent", "PyIceberg/0.10.0"),
        ("content-length", length),
        ("host", "localhost:8788"),
        ("x-amz-date", SIGNED_AT),
    ]
}

fn config() -> Vector {
    let mut headers = common("0");
    headers.extend([
        (
            "x-amz-content-sha256",
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        ),
        (
            "authorization",
            "AWS4-HMAC-SHA256 Credential=CRAB0190F3C1A2B37000800000000000001A/20261207/us-east-1/execute-api/aws4_request, SignedHeaders=accept;accept-encoding;content-length;content-type;host;x-amz-content-sha256;x-amz-date;x-client-version, Signature=72c86f7a5748cea157bd6cd074fabcef07708497e720e1d01af72503a72ec256",
        ),
    ]);
    Vector {
        method: Method::GET,
        target: "/api/iceberg/v1/config?warehouse=acme%2Fdatasets%2Fmain",
        body: b"",
        headers,
    }
}

fn commit() -> Vector {
    let mut headers = common("32");
    headers.push((
        "authorization",
        "AWS4-HMAC-SHA256 Credential=CRAB0190F3C1A2B37000800000000000001A/20261207/us-east-1/execute-api/aws4_request, SignedHeaders=accept;accept-encoding;content-length;content-type;host;x-amz-date;x-client-version, Signature=227693249b9b683d39f959fc427e12a772a263fed72bc451984a29b5508113f5",
    ));
    Vector {
        method: Method::POST,
        target: "/api/iceberg/v1/0190f3c1a2b37000800000000000001a.cmVmcy9oZWFkcy9tYWlu/namespaces/analytics%1Fdaily/tables/events",
        body: br#"{"requirements":[],"updates":[]}"#,
        headers,
    }
}

fn check(vector: &Vector, secret: &str, now: SystemTime) -> Result<(), SignatureError> {
    let headers: HeaderMap = vector
        .headers
        .iter()
        .map(|(name, value)| {
            (
                HeaderName::from_static(name),
                HeaderValue::from_static(value),
            )
        })
        .collect();
    let uri: Uri = vector.target.parse().unwrap();
    let request = SignedRequest {
        method: &vector.method,
        uri: &uri,
        headers: &headers,
        body: vector.body,
    };
    verify(secret, &Authorization::parse(&headers)?, &request, now)
}

fn signed_at() -> SystemTime {
    parse_timestamp(SIGNED_AT).unwrap()
}

#[test]
fn botocore_signatures_verify() {
    for vector in [config(), commit()] {
        assert!(
            check(&vector, SECRET, signed_at()).is_ok(),
            "{}",
            vector.target
        );
    }
}

#[test]
fn a_changed_request_or_secret_fails() {
    let mut body = commit();
    body.body = br#"{"requirements":[],"updates":[{}]}"#;
    let mut path = commit();
    path.target = "/api/iceberg/v1/0190f3c1a2b37000800000000000001a.cmVmcy9oZWFkcy9tYWlu/namespaces/analytics%1Fdaily/tables/other";
    let mut query = config();
    query.target = "/api/iceberg/v1/config?warehouse=acme%2Fdatasets%2Fdev";
    for vector in [body, path, query] {
        assert!(
            matches!(
                check(&vector, SECRET, signed_at()),
                Err(SignatureError::Mismatch)
            ),
            "{}",
            vector.target
        );
    }
    let other = "fedcba9876543210fedcba9876543210fedcba98";
    assert!(matches!(
        check(&config(), other, signed_at()),
        Err(SignatureError::Mismatch)
    ));
}

#[test]
fn signatures_expire_after_fifteen_minutes() {
    let late = signed_at() + Duration::from_secs(16 * 60);
    let early = signed_at() - Duration::from_secs(16 * 60);
    for now in [late, early] {
        assert!(matches!(
            check(&config(), SECRET, now),
            Err(SignatureError::Expired)
        ));
    }
    let within = signed_at() + Duration::from_secs(14 * 60);
    assert!(check(&config(), SECRET, within).is_ok());
}

#[test]
fn authorization_must_sign_host_and_date() {
    let mut unsigned = config();
    unsigned
        .headers
        .retain(|(name, _)| *name != "authorization");
    assert!(matches!(
        check(&unsigned, SECRET, signed_at()),
        Err(SignatureError::Unsigned)
    ));
    let mut hostless = config();
    for (name, value) in &mut hostless.headers {
        if *name == "authorization" {
            *value = "AWS4-HMAC-SHA256 Credential=CRAB0190F3C1A2B37000800000000000001A/20261207/us-east-1/execute-api/aws4_request, SignedHeaders=x-amz-date, Signature=72c86f7a5748cea157bd6cd074fabcef07708497e720e1d01af72503a72ec256";
        }
    }
    assert!(matches!(
        check(&hostless, SECRET, signed_at()),
        Err(SignatureError::Malformed)
    ));
}

#[test]
fn paths_sign_encoded_again_and_queries_sign_sorted() {
    assert_eq!(
        (
            canonical_path("/v1/p/namespaces/a%1Fb"),
            canonical_path("/a//b/./c/../d/"),
            canonical_path(""),
            canonical_query("b=2&a=x+y&c=%2f&d"),
        ),
        (
            "/v1/p/namespaces/a%251Fb".to_owned(),
            "/a/b/d/".to_owned(),
            "/".to_owned(),
            "a=x%20y&b=2&c=%2F&d=".to_owned(),
        )
    );
}
