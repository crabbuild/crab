use super::*;

// ── from_store_url: recognised schemes ──────────────────────────

#[test]
fn from_store_url_s3_with_path() {
    assert_eq!(
        Provider::from_store_url("s3://bucket/path"),
        Some(Provider::S3)
    );
}

#[test]
fn from_store_url_gs_with_path() {
    assert_eq!(
        Provider::from_store_url("gs://bucket/path"),
        Some(Provider::Gcs)
    );
}

#[test]
fn from_store_url_az_with_path() {
    assert_eq!(
        Provider::from_store_url("az://bucket/path"),
        Some(Provider::Azure)
    );
}

// ── from_store_url: case-insensitive ────────────────────────────

#[test]
fn from_store_url_s3_uppercase() {
    assert_eq!(
        Provider::from_store_url("S3://bucket/path"),
        Some(Provider::S3)
    );
}

#[test]
fn from_store_url_gs_uppercase() {
    assert_eq!(
        Provider::from_store_url("GS://bucket/path"),
        Some(Provider::Gcs)
    );
}

#[test]
fn from_store_url_az_uppercase() {
    assert_eq!(
        Provider::from_store_url("AZ://bucket/path"),
        Some(Provider::Azure)
    );
}

#[test]
fn from_store_url_mixed_case() {
    assert_eq!(
        Provider::from_store_url("S3://Bucket/Path"),
        Some(Provider::S3)
    );
    assert_eq!(Provider::from_store_url("Gs://Bucket"), Some(Provider::Gcs));
    assert_eq!(
        Provider::from_store_url("Az://container"),
        Some(Provider::Azure)
    );
}

// ── from_store_url: unknown schemes ─────────────────────────────

#[test]
fn from_store_url_http_returns_none() {
    assert_eq!(Provider::from_store_url("http://example.com"), None);
}

#[test]
fn from_store_url_ftp_returns_none() {
    assert_eq!(Provider::from_store_url("ftp://files.example.com"), None);
}

#[test]
fn from_store_url_empty_returns_none() {
    assert_eq!(Provider::from_store_url(""), None);
}

#[test]
fn from_store_url_bare_text_returns_none() {
    assert_eq!(Provider::from_store_url("not-a-url"), None);
}

// ── from_store_url: edge cases ──────────────────────────────────

#[test]
fn from_store_url_scheme_only_no_path() {
    assert_eq!(Provider::from_store_url("s3://"), Some(Provider::S3));
    assert_eq!(Provider::from_store_url("gs://"), Some(Provider::Gcs));
    assert_eq!(Provider::from_store_url("az://"), Some(Provider::Azure));
}

#[test]
fn from_store_url_scheme_with_trailing_slash() {
    assert_eq!(Provider::from_store_url("s3://bucket/"), Some(Provider::S3));
    assert_eq!(
        Provider::from_store_url("gs://bucket/"),
        Some(Provider::Gcs)
    );
    assert_eq!(
        Provider::from_store_url("az://container/"),
        Some(Provider::Azure)
    );
}

#[test]
fn from_store_url_scheme_prefix_not_enough() {
    // "s3" without "://" should not match.
    assert_eq!(Provider::from_store_url("s3"), None);
    assert_eq!(Provider::from_store_url("s3:"), None);
    assert_eq!(Provider::from_store_url("s3:/"), None);
}
