//! Provider-verified SHA-256 for single PUTs and one-part S3 copies.

use super::{ETag, Store};
use base64::{Engine, engine::general_purpose::STANDARD};
use object_store::path::Path;
use object_store::signer::SignedUrlOptions;
use reqwest::{Method, StatusCode, header};
use sha2::{Digest, Sha256};
use std::time::Duration;

impl Store {
    /// Return the validator from a matching, checksum-enabled origin HEAD.
    ///
    /// Absence of proof requires byte verification. Never use user metadata,
    /// a multipart ETag or a subsequent HEAD as a content digest.
    pub async fn s3_sha256_proof(&self, path: &Path, oid: &[u8; 32], size: u64) -> Option<ETag> {
        let client = self.checksum_client.as_ref()?;
        if !self.can_read_signed() || self.read_prefix_target_identity(path).is_none() {
            return None;
        }
        let mode = header::HeaderName::from_static("x-amz-checksum-mode");
        let enabled = header::HeaderValue::from_static("ENABLED");
        let options = SignedUrlOptions::new().with_signed_header(mode.clone(), enabled.clone());
        let url = self
            .signer
            .as_ref()?
            .signed_url_opts(Method::HEAD, path, Duration::from_secs(30), &options)
            .await
            .ok()?;
        // A provider without checksum HEAD support still has the ordinary
        // authenticated GET path. Never include a capability URL in errors.
        let response = client.head(url).header(mode, enabled).send().await.ok()?;
        if response.status() != StatusCode::OK {
            return None;
        }
        proof(response.headers(), oid, size)
    }
}

fn proof(headers: &header::HeaderMap, oid: &[u8; 32], size: u64) -> Option<ETag> {
    // A range or an ambiguous response cannot prove the full object.
    if headers.contains_key(header::CONTENT_RANGE)
        || [
            "content-length",
            "x-amz-checksum-sha256",
            "x-amz-checksum-type",
            "etag",
            "x-amz-version-id",
        ]
        .iter()
        .any(|name| headers.get_all(*name).iter().nth(1).is_some())
    {
        return None;
    }
    let text = |name: &str| headers.get(name)?.to_str().ok();
    if text("content-length")?.parse::<u64>().ok()? != size {
        return None;
    }
    let digest = text("x-amz-checksum-sha256")?;
    let kind = match headers.get("x-amz-checksum-type") {
        Some(kind) => Some(kind.to_str().ok()?),
        None => None,
    };
    let valid = match kind {
        None | Some("FULL_OBJECT") => digest == STANDARD.encode(oid),
        // A single copied part spans the whole object. With two or more
        // parts, the checksum cannot be derived from the LFS OID.
        Some("COMPOSITE") => digest.strip_suffix("-1")? == STANDARD.encode(Sha256::digest(oid)),
        _ => false,
    };
    valid.then(|| ETag {
        e_tag: text("etag").map(str::to_owned),
        version: text("x-amz-version-id").map(str::to_owned),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_exact_provider_checksums_prove_the_whole_object() {
        let oid: [u8; 32] = Sha256::digest(b"hello").into();
        let full = STANDARD.encode(oid);
        let composite = STANDARD.encode(Sha256::digest(oid));
        for (kind, digest, valid) in [
            (None, full.clone(), true),
            (Some("FULL_OBJECT"), full.clone(), true),
            (Some("COMPOSITE"), format!("{composite}-1"), true),
            (Some("COMPOSITE"), format!("{composite}-2"), false),
            (Some("COMPOSITE"), format!("{full}-1"), false),
            (None, format!("{composite}-1"), false),
            (Some("UNKNOWN"), full.clone(), false),
        ] {
            let mut headers = header::HeaderMap::new();
            headers.insert(header::CONTENT_LENGTH, "5".parse().unwrap());
            headers.insert(header::ETAG, "\"original\"".parse().unwrap());
            headers.insert("x-amz-version-id", "v1".parse().unwrap());
            headers.insert("x-amz-meta-sha256", full.parse().unwrap());
            assert!(proof(&headers, &oid, 5).is_none());
            headers.insert("x-amz-checksum-sha256", digest.parse().unwrap());
            if let Some(kind) = kind {
                headers.insert("x-amz-checksum-type", kind.parse().unwrap());
            }
            let result = proof(&headers, &oid, 5);
            assert_eq!(result.is_some(), valid, "{kind:?} {digest}");
            if let Some(identity) = result {
                assert_eq!(identity.e_tag.as_deref(), Some("\"original\""));
                assert_eq!(identity.version.as_deref(), Some("v1"));
            }
            assert!(proof(&headers, &oid, 4).is_none());
            assert!(proof(&headers, &[0; 32], 5).is_none());
            headers.append("x-amz-checksum-sha256", full.parse().unwrap());
            assert!(proof(&headers, &oid, 5).is_none());
        }
    }
}
