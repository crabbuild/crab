//! S3 semantics shared by every surface that serves Crab repositories over S3.
//!
//! The gateway and `crab-server` answer conditions, listings, and unsupported
//! extensions with these rules, so one key behaves the same on both.

use std::time::{Duration, UNIX_EPOCH};

use base64::Engine as _;
use bytes::Bytes;
use s3s::{
    S3Result,
    dto::{
        ChecksumAlgorithm, CompleteMultipartUploadInput, CopyObjectInput,
        CreateMultipartUploadInput, DeleteObjectInput, ETag, ETagCondition, EncodingType,
        GetObjectInput, HeadObjectInput, ListObjectsV2Input, MetadataDirective,
        OptionalObjectAttributes, OptionalObjectAttributesList, PutObjectInput, StorageClass,
        Timestamp, UploadPartInput,
    },
    s3_error,
};

use crate::namespace;

/// Lists visible blobs or grouped prefixes in key order, skipping tree paths
/// that cannot be S3 keys while still returning `limit` items when possible.
pub async fn list_visible_tree_blobs(
    snapshot: &crab_remote_git::RemoteGitSnapshot,
    prefix: Bytes,
    after: Option<Bytes>,
    delimiter: Option<u8>,
    limit: usize,
    operation: &crab_remote_git::OperationContext,
) -> crab_remote_git::Result<crab_remote_git::TreeListingPage> {
    let mut cursor = after;
    let mut items = Vec::with_capacity(limit.saturating_add(1));
    loop {
        let page = snapshot
            .list_tree_blobs(
                &crab_remote_git::TreeListingRequest::new(
                    prefix.clone(),
                    cursor.clone(),
                    delimiter,
                    limit,
                )?,
                operation,
            )
            .await?;
        let raw_last = page
            .items
            .last()
            .map(|item| Bytes::copy_from_slice(item.path()));
        items.extend(
            page.items
                .into_iter()
                .filter(|item| namespace::listable_path(item.path())),
        );
        if items.len() > limit {
            items.truncate(limit);
            return Ok(crab_remote_git::TreeListingPage {
                items,
                has_more: true,
            });
        }
        if !page.has_more {
            return Ok(crab_remote_git::TreeListingPage {
                items,
                has_more: false,
            });
        }
        cursor = Some(raw_last.ok_or(crab_remote_git::Error::InternalInvariant {
            invariant: "tree listing returned an empty page with more results",
        })?);
    }
}

/// Rejects listing options Crab cannot answer truthfully.
pub fn reject_list_extensions(input: &ListObjectsV2Input) -> S3Result<()> {
    if input
        .delimiter
        .as_deref()
        .is_some_and(|value| !value.is_empty() && value != "/")
        || input.expected_bucket_owner.is_some()
        || input.fetch_owner.is_some()
        || !supported_list_attributes(input.optional_object_attributes.as_ref())
        || input.request_payer.is_some()
    {
        return Err(s3_error!(NotImplemented));
    }
    Ok(())
}

fn supported_list_attributes(values: Option<&OptionalObjectAttributesList>) -> bool {
    values.is_none_or(|values| {
        values
            .iter()
            .all(|value| value.as_str() == OptionalObjectAttributes::RESTORE_STATUS)
    })
}

/// Rejects versioning, requester-pays, and customer-key reads.
pub fn reject_get_extensions(input: &GetObjectInput) -> S3Result<()> {
    if input.expected_bucket_owner.is_some()
        || input.version_id.is_some()
        || input.request_payer.is_some()
        || input.sse_customer_algorithm.is_some()
        || input.sse_customer_key.is_some()
        || input.sse_customer_key_md5.is_some()
    {
        return Err(s3_error!(NotImplemented));
    }
    Ok(())
}

/// Rejects versioning, requester-pays, and customer-key metadata reads.
pub fn reject_head_extensions(input: &HeadObjectInput) -> S3Result<()> {
    if input.expected_bucket_owner.is_some()
        || input.version_id.is_some()
        || input.request_payer.is_some()
        || input.sse_customer_algorithm.is_some()
        || input.sse_customer_key.is_some()
        || input.sse_customer_key_md5.is_some()
    {
        return Err(s3_error!(NotImplemented));
    }
    Ok(())
}

/// Rejects ACLs, encryption, Object Lock, and other storage options Crab
/// cannot honor on a write.
pub fn reject_put_extensions(input: &PutObjectInput) -> S3Result<()> {
    if input.acl.is_some()
        || input.bucket_key_enabled.is_some()
        || input.expected_bucket_owner.is_some()
        || input.grant_full_control.is_some()
        || input.grant_read.is_some()
        || input.grant_read_acp.is_some()
        || input.grant_write_acp.is_some()
        || input.object_lock_legal_hold_status.is_some()
        || input.object_lock_mode.is_some()
        || input.object_lock_retain_until_date.is_some()
        || input.request_payer.is_some()
        || input.server_side_encryption.is_some()
        || input.sse_customer_algorithm.is_some()
        || input.sse_customer_key.is_some()
        || input.sse_customer_key_md5.is_some()
        || input.ssekms_encryption_context.is_some()
        || input.ssekms_key_id.is_some()
        || !standard_storage_class(input.storage_class.as_ref())
        || input.website_redirect_location.is_some()
        || input.write_offset_bytes.is_some()
    {
        return Err(s3_error!(NotImplemented));
    }
    Ok(())
}

/// Whether a write keeps the only storage class Crab has.
pub fn standard_storage_class(storage_class: Option<&StorageClass>) -> bool {
    storage_class.is_none_or(|value| value.as_str() == StorageClass::STANDARD)
}

/// Rejects versioned, MFA, and governance-bypass deletes.
pub fn reject_delete_extensions(input: &DeleteObjectInput) -> S3Result<()> {
    if input.bypass_governance_retention.is_some()
        || input.expected_bucket_owner.is_some()
        || input.if_match_last_modified_time.is_some()
        || input.if_match_size.is_some()
        || input.mfa.is_some()
        || input.request_payer.is_some()
        || input.version_id.is_some()
    {
        return Err(s3_error!(NotImplemented));
    }
    Ok(())
}

/// The condition of one DeleteObjects entry.
pub fn multi_delete_condition(etag: Option<ETag>) -> Option<ETagCondition> {
    // s3s decodes the XML wildcard as a strong ETag containing `*`.
    etag.map(|etag| match etag {
        ETag::Strong(value) if value == "*" => ETagCondition::Any,
        etag => ETagCondition::ETag(etag),
    })
}

/// Which failure a satisfied `If-None-Match` or `If-Modified-Since` reports.
#[derive(Clone, Copy)]
pub enum ConditionContext {
    /// A read answers `NotModified`.
    Read,
    /// A copy source answers `PreconditionFailed`.
    CopySource,
}

/// Evaluates S3 request conditions against an object's strong ETag and
/// modification time, with RFC 7232 precedence.
pub fn evaluate_conditions(
    if_match: Option<&ETagCondition>,
    if_none_match: Option<&ETagCondition>,
    if_modified_since: Option<&Timestamp>,
    if_unmodified_since: Option<&Timestamp>,
    etag: &str,
    modified: &Timestamp,
    context: ConditionContext,
) -> S3Result<()> {
    let actual = ETag::Strong(etag.to_owned());
    if let Some(condition) = if_match {
        let matches = match condition {
            ETagCondition::Any => true,
            ETagCondition::ETag(expected) => actual.strong_cmp(expected),
        };
        if !matches {
            return Err(s3_error!(PreconditionFailed));
        }
    } else if if_unmodified_since.is_some_and(|expected| modified > expected) {
        return Err(s3_error!(PreconditionFailed));
    }
    if let Some(condition) = if_none_match {
        let matches = match condition {
            ETagCondition::Any => true,
            ETagCondition::ETag(expected) => actual.weak_cmp(expected),
        };
        if matches {
            return Err(condition_not_modified(context));
        }
    } else if if_modified_since.is_some_and(|expected| modified <= expected) {
        return Err(condition_not_modified(context));
    }
    Ok(())
}

fn condition_not_modified(context: ConditionContext) -> s3s::S3Error {
    match context {
        ConditionContext::Read => s3_error!(NotModified),
        ConditionContext::CopySource => s3_error!(PreconditionFailed),
    }
}

/// Converts Unix seconds, such as a commit time, into an S3 timestamp.
pub fn timestamp(seconds: i64) -> S3Result<Timestamp> {
    let seconds = u64::try_from(seconds).map_err(|_| s3_error!(InternalError))?;
    UNIX_EPOCH
        .checked_add(Duration::from_secs(seconds))
        .map(Timestamp::from)
        .ok_or_else(|| s3_error!(InternalError))
}

/// Whether a listing asked for URL-encoded keys.
pub fn list_url_encoding(encoding: Option<&EncodingType>) -> S3Result<bool> {
    match encoding {
        None => Ok(false),
        Some(value) if value.as_str() == EncodingType::URL => Ok(true),
        Some(_) => Err(s3_error!(InvalidArgument, "Unsupported list encoding type")),
    }
}

/// Encodes an optional listing value when URL encoding was requested.
pub fn encode_list_option(value: Option<String>, enabled: bool) -> Option<String> {
    value.map(|value| encode_list_value(&value, enabled))
}

/// Encodes one listing value when URL encoding was requested.
pub fn encode_list_value(value: &str, enabled: bool) -> String {
    if enabled {
        percent_encoding::utf8_percent_encode(value, percent_encoding::NON_ALPHANUMERIC).to_string()
    } else {
        value.to_owned()
    }
}

/// Maps a key outside the namespace to the S3 error clients expect.
pub fn namespace_error(error: namespace::NamespaceError) -> s3s::S3Error {
    match error {
        namespace::NamespaceError::MissingObject => s3_error!(NoSuchKey),
        _ => s3_error!(InvalidArgument),
    }
}

/// Selects up to `limit` branch folders (`main/`, `feature%2Fx/`) that start
/// with `prefix` and follow `after` in key order, and whether more follow.
pub fn select_ref_keys(
    entries: &[crab_remote_git::RepositoryRef],
    prefix: &str,
    after: Option<&str>,
    limit: usize,
) -> (Vec<String>, bool) {
    use std::collections::BinaryHeap;

    if limit == 0 {
        return (Vec::new(), false);
    }
    let retain = limit.saturating_add(1);
    let mut selected = BinaryHeap::with_capacity(retain);
    for key in entries
        .iter()
        .filter_map(|reference| reference.name.strip_prefix("refs/heads/"))
        .map(|branch| {
            format!(
                "{}/",
                percent_encoding::utf8_percent_encode(branch, percent_encoding::NON_ALPHANUMERIC)
            )
        })
        .filter(|key| key.starts_with(prefix) && after.is_none_or(|marker| key.as_str() > marker))
    {
        if selected.len() < retain {
            selected.push(key);
        } else if selected.peek().is_some_and(|largest| key < *largest) {
            selected.pop();
            selected.push(key);
        }
    }
    let truncated = selected.len() > limit;
    let mut keys = selected.into_sorted_vec();
    keys.truncate(limit);
    (keys, truncated)
}

/// The destination `If-Match` and `If-None-Match` of a CopyObject request.
pub fn copy_destination_conditions(
    headers: &http::HeaderMap,
) -> S3Result<(Option<ETagCondition>, Option<ETagCondition>)> {
    // The s3s model does not expose destination COPY conditions. Read the
    // authenticated original headers so this official surface is not ignored.
    Ok((
        etag_condition_header(headers, http::header::IF_MATCH)?,
        etag_condition_header(headers, http::header::IF_NONE_MATCH)?,
    ))
}

fn etag_condition_header(
    headers: &http::HeaderMap,
    name: http::header::HeaderName,
) -> S3Result<Option<ETagCondition>> {
    let mut values = headers.get_all(&name).iter();
    let Some(value) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Err(s3_error!(InvalidRequest, "Duplicate write precondition"));
    }
    ETagCondition::parse_http_header(value.as_bytes())
        .map(Some)
        .map_err(|_| s3_error!(InvalidRequest, "Invalid write precondition"))
}

/// Rejects copy options Crab cannot honor, such as ACLs, encryption, Object
/// Lock, and metadata directives other than COPY and REPLACE.
pub fn reject_copy_extensions(input: &CopyObjectInput) -> S3Result<()> {
    let directive_supported = input.metadata_directive.as_ref().is_none_or(|value| {
        matches!(
            value.as_str(),
            MetadataDirective::COPY | MetadataDirective::REPLACE
        )
    });
    if !directive_supported
        || input.acl.is_some()
        || input.bucket_key_enabled.is_some()
        || input.copy_source_sse_customer_algorithm.is_some()
        || input.copy_source_sse_customer_key.is_some()
        || input.copy_source_sse_customer_key_md5.is_some()
        || input.expected_bucket_owner.is_some()
        || input.expected_source_bucket_owner.is_some()
        || input.grant_full_control.is_some()
        || input.grant_read.is_some()
        || input.grant_read_acp.is_some()
        || input.grant_write_acp.is_some()
        || input.object_lock_legal_hold_status.is_some()
        || input.object_lock_mode.is_some()
        || input.object_lock_retain_until_date.is_some()
        || input.request_payer.is_some()
        || input.server_side_encryption.is_some()
        || input.sse_customer_algorithm.is_some()
        || input.sse_customer_key.is_some()
        || input.sse_customer_key_md5.is_some()
        || input.ssekms_encryption_context.is_some()
        || input.ssekms_key_id.is_some()
        || !standard_storage_class(input.storage_class.as_ref())
        || input.website_redirect_location.is_some()
    {
        return Err(s3_error!(NotImplemented));
    }
    Ok(())
}

/// Rejects ACLs, encryption, Object Lock, and other storage options on a
/// multipart upload.
pub fn reject_create_multipart_extensions(input: &CreateMultipartUploadInput) -> S3Result<()> {
    if input.acl.is_some()
        || input.bucket_key_enabled.is_some()
        || input.expected_bucket_owner.is_some()
        || input.grant_full_control.is_some()
        || input.grant_read.is_some()
        || input.grant_read_acp.is_some()
        || input.grant_write_acp.is_some()
        || input.object_lock_legal_hold_status.is_some()
        || input.object_lock_mode.is_some()
        || input.object_lock_retain_until_date.is_some()
        || input.request_payer.is_some()
        || input.server_side_encryption.is_some()
        || input.sse_customer_algorithm.is_some()
        || input.sse_customer_key.is_some()
        || input.sse_customer_key_md5.is_some()
        || input.ssekms_encryption_context.is_some()
        || input.ssekms_key_id.is_some()
        || !standard_storage_class(input.storage_class.as_ref())
        || input.website_redirect_location.is_some()
    {
        return Err(s3_error!(NotImplemented));
    }
    Ok(())
}

/// Rejects customer-key encryption and requester-pays options on a part.
pub fn reject_upload_part_extensions(input: &UploadPartInput) -> S3Result<()> {
    if input.expected_bucket_owner.is_some()
        || input.request_payer.is_some()
        || input.sse_customer_algorithm.is_some()
        || input.sse_customer_key.is_some()
        || input.sse_customer_key_md5.is_some()
    {
        return Err(s3_error!(NotImplemented));
    }
    Ok(())
}

/// Rejects customer-key encryption and requester-pays options on completion.
pub fn reject_complete_multipart_extensions(input: &CompleteMultipartUploadInput) -> S3Result<()> {
    if input.expected_bucket_owner.is_some()
        || input.request_payer.is_some()
        || input.sse_customer_algorithm.is_some()
        || input.sse_customer_key.is_some()
        || input.sse_customer_key_md5.is_some()
    {
        return Err(s3_error!(NotImplemented));
    }
    Ok(())
}

/// Content of at most this many bytes stays a Git blob by default; larger S3
/// writes become Git LFS objects.
pub const DEFAULT_GIT_BLOB_MAX_BYTES: u64 = 1024 * 1024;

/// Every digest an S3 request can check, from one pass over its content.
pub struct Digests {
    pub md5: [u8; 16],
    pub sha1: [u8; 20],
    pub sha256: [u8; 32],
    pub crc32: u32,
    pub crc32c: u32,
    pub crc64nvme: u64,
    pub blake3: [u8; 32],
}

/// Computes [`Digests`] incrementally.
pub struct Digester {
    size: u64,
    md5: md5::Md5,
    sha1: sha1::Sha1,
    sha256: sha2::Sha256,
    crc32: crc_fast::Digest,
    crc32c: crc_fast::Digest,
    crc64nvme: crc_fast::Digest,
    blake3: blake3::Hasher,
}

impl Default for Digester {
    fn default() -> Self {
        Self::new()
    }
}

impl Digester {
    #[must_use]
    pub fn new() -> Self {
        Self {
            size: 0,
            md5: md5::Md5::default(),
            sha1: sha1::Sha1::default(),
            sha256: sha2::Sha256::default(),
            crc32: crc_fast::Digest::new(crc_fast::CrcAlgorithm::Crc32IsoHdlc),
            crc32c: crc_fast::Digest::new(crc_fast::CrcAlgorithm::Crc32Iscsi),
            crc64nvme: crc_fast::Digest::new(crc_fast::CrcAlgorithm::Crc64Nvme),
            blake3: blake3::Hasher::new(),
        }
    }

    pub fn update(&mut self, bytes: &[u8]) {
        self.size = self.size.saturating_add(bytes.len() as u64);
        md5::Digest::update(&mut self.md5, bytes);
        sha1::Digest::update(&mut self.sha1, bytes);
        sha2::Digest::update(&mut self.sha256, bytes);
        self.crc32.update(bytes);
        self.crc32c.update(bytes);
        self.crc64nvme.update(bytes);
        self.blake3.update(bytes);
    }

    /// Bytes digested so far.
    #[must_use]
    pub const fn size(&self) -> u64 {
        self.size
    }

    #[must_use]
    pub fn finish(self) -> (u64, Digests) {
        // CRC-32 values occupy the low 32 bits of the shared 64-bit result.
        let low = |value: u64| (value & u64::from(u32::MAX)) as u32;
        (
            self.size,
            Digests {
                md5: md5::Digest::finalize(self.md5).into(),
                sha1: sha1::Digest::finalize(self.sha1).into(),
                sha256: sha2::Digest::finalize(self.sha256).into(),
                crc32: low(self.crc32.finalize()),
                crc32c: low(self.crc32c.finalize()),
                crc64nvme: self.crc64nvme.finalize(),
                blake3: *self.blake3.finalize().as_bytes(),
            },
        )
    }
}

/// The checksums an S3 write supplied in its headers, trailers, or body.
#[derive(Clone, Default)]
pub struct RequestChecksums {
    pub(crate) algorithm: Option<ChecksumAlgorithm>,
    pub(crate) crc32: Option<String>,
    pub(crate) crc32c: Option<String>,
    pub(crate) crc64nvme: Option<String>,
    pub(crate) sha1: Option<String>,
    pub(crate) sha256: Option<String>,
}

impl From<&PutObjectInput> for RequestChecksums {
    fn from(input: &PutObjectInput) -> Self {
        Self {
            algorithm: input.checksum_algorithm.clone(),
            crc32: input.checksum_crc32.clone(),
            crc32c: input.checksum_crc32c.clone(),
            crc64nvme: input.checksum_crc64nvme.clone(),
            sha1: input.checksum_sha1.clone(),
            sha256: input.checksum_sha256.clone(),
        }
    }
}

impl RequestChecksums {
    /// The checksums an UploadPart request supplied.
    pub fn from_upload_part(input: &UploadPartInput) -> Self {
        Self {
            algorithm: input.checksum_algorithm.clone(),
            crc32: input.checksum_crc32.clone(),
            crc32c: input.checksum_crc32c.clone(),
            crc64nvme: input.checksum_crc64nvme.clone(),
            sha1: input.checksum_sha1.clone(),
            sha256: input.checksum_sha256.clone(),
        }
    }

    /// The whole-object checksums a CompleteMultipartUpload request supplied.
    pub fn from_complete(input: &CompleteMultipartUploadInput) -> Self {
        Self {
            algorithm: None,
            crc32: input.checksum_crc32.clone(),
            crc32c: input.checksum_crc32c.clone(),
            crc64nvme: input.checksum_crc64nvme.clone(),
            sha1: input.checksum_sha1.clone(),
            sha256: input.checksum_sha256.clone(),
        }
    }

    /// Adds checksums sent as aws-chunked trailers; conflicting values fail.
    pub fn merge_trailers(&mut self, trailers: Option<&s3s::TrailingHeaders>) -> S3Result<()> {
        let Some(headers) = trailers.and_then(s3s::TrailingHeaders::take) else {
            return Ok(());
        };
        merge_checksum_header(&mut self.crc32, &headers, "x-amz-checksum-crc32")?;
        merge_checksum_header(&mut self.crc32c, &headers, "x-amz-checksum-crc32c")?;
        merge_checksum_header(&mut self.crc64nvme, &headers, "x-amz-checksum-crc64nvme")?;
        merge_checksum_header(&mut self.sha1, &headers, "x-amz-checksum-sha1")?;
        merge_checksum_header(&mut self.sha256, &headers, "x-amz-checksum-sha256")?;
        Ok(())
    }

    /// Adds checksums sent as headers; conflicting values fail.
    pub fn merge_headers(&mut self, headers: &http::HeaderMap) -> S3Result<()> {
        merge_checksum_header(&mut self.crc32, headers, "x-amz-checksum-crc32")?;
        merge_checksum_header(&mut self.crc32c, headers, "x-amz-checksum-crc32c")?;
        merge_checksum_header(&mut self.crc64nvme, headers, "x-amz-checksum-crc64nvme")?;
        merge_checksum_header(&mut self.sha1, headers, "x-amz-checksum-sha1")?;
        merge_checksum_header(&mut self.sha256, headers, "x-amz-checksum-sha256")?;
        Ok(())
    }

    /// Verifies the supplied checksum against the content's digests.
    pub fn verify(&self, digests: &Digests) -> S3Result<()> {
        self.ensure_single_value()?;
        self.verify_values(digests)?;
        if let Some(algorithm) = &self.algorithm {
            let supplied = match algorithm.as_str() {
                ChecksumAlgorithm::CRC32 => self.crc32.is_some(),
                ChecksumAlgorithm::CRC32C => self.crc32c.is_some(),
                ChecksumAlgorithm::CRC64NVME => self.crc64nvme.is_some(),
                ChecksumAlgorithm::SHA1 => self.sha1.is_some(),
                ChecksumAlgorithm::SHA256 => self.sha256.is_some(),
                _ => return Err(s3_error!(InvalidRequest, "Unsupported checksum algorithm")),
            };
            if !supplied {
                return Err(s3_error!(InvalidRequest, "Checksum value is missing"));
            }
        }
        Ok(())
    }

    /// Verifies every supplied checksum value, whatever the algorithm header.
    pub fn verify_values(&self, digests: &Digests) -> S3Result<()> {
        verify_base64_checksum(self.crc32.as_deref(), &digests.crc32.to_be_bytes())?;
        verify_base64_checksum(self.crc32c.as_deref(), &digests.crc32c.to_be_bytes())?;
        verify_base64_checksum(self.crc64nvme.as_deref(), &digests.crc64nvme.to_be_bytes())?;
        verify_base64_checksum(self.sha1.as_deref(), &digests.sha1)?;
        verify_base64_checksum(self.sha256.as_deref(), &digests.sha256)?;
        Ok(())
    }

    /// Whether no checksum value was supplied.
    pub fn values_empty(&self) -> bool {
        self.crc32.is_none()
            && self.crc32c.is_none()
            && self.crc64nvme.is_none()
            && self.sha1.is_none()
            && self.sha256.is_none()
    }

    /// Rejects requests that supply more than one checksum algorithm.
    pub fn ensure_single_value(&self) -> S3Result<()> {
        let count = [
            self.crc32.is_some(),
            self.crc32c.is_some(),
            self.crc64nvme.is_some(),
            self.sha1.is_some(),
            self.sha256.is_some(),
        ]
        .into_iter()
        .filter(|present| *present)
        .count();
        if count > 1 {
            return Err(s3_error!(
                InvalidRequest,
                "Only one object checksum algorithm can be supplied"
            ));
        }
        Ok(())
    }

    /// Whether a value for `algorithm` was supplied.
    pub fn has_algorithm(&self, algorithm: &str) -> bool {
        match algorithm {
            ChecksumAlgorithm::CRC32 => self.crc32.is_some(),
            ChecksumAlgorithm::CRC32C => self.crc32c.is_some(),
            ChecksumAlgorithm::CRC64NVME => self.crc64nvme.is_some(),
            ChecksumAlgorithm::SHA1 => self.sha1.is_some(),
            ChecksumAlgorithm::SHA256 => self.sha256.is_some(),
            _ => false,
        }
    }
}

fn merge_checksum_header(
    current: &mut Option<String>,
    headers: &http::HeaderMap,
    name: &'static str,
) -> S3Result<()> {
    let Some(value) = headers.get(name) else {
        return Ok(());
    };
    let value = value
        .to_str()
        .map_err(|_| s3_error!(InvalidDigest))?
        .to_owned();
    if current.as_ref().is_some_and(|current| current != &value) {
        return Err(s3_error!(BadDigest));
    }
    *current = Some(value);
    Ok(())
}

fn verify_base64_checksum(expected: Option<&str>, actual: &[u8]) -> S3Result<()> {
    let Some(expected) = expected else {
        return Ok(());
    };
    let expected = base64::engine::general_purpose::STANDARD
        .decode(expected)
        .map_err(|_| s3_error!(InvalidDigest))?;
    if expected.as_slice() != actual {
        return Err(s3_error!(BadDigest));
    }
    Ok(())
}

/// The `.gitattributes` line that tracks exactly `filename` with Git LFS.
pub fn lfs_attributes_line(filename: &[u8]) -> String {
    format!(
        "{} filter=lfs diff=lfs merge=lfs -text",
        quote_literal_attribute_pattern(filename)
    )
}

/// The `.gitattributes` line that tracks exactly `filename` with Crab.
pub fn crab_attributes_line(filename: &[u8]) -> String {
    format!(
        "{} filter=crab diff=crab merge=crab -text",
        quote_literal_attribute_pattern(filename)
    )
}

fn quote_literal_attribute_pattern(filename: &[u8]) -> String {
    let mut pattern = Vec::with_capacity(filename.len() + 1);
    pattern.push(b'/');
    for byte in filename {
        if matches!(byte, b'\\' | b'*' | b'?' | b'[' | b']') {
            pattern.push(b'\\');
        }
        pattern.push(*byte);
    }

    let mut quoted = String::with_capacity(pattern.len() + 2);
    quoted.push('"');
    for byte in pattern {
        match byte {
            b'"' => quoted.push_str("\\\""),
            b'\\' => quoted.push_str("\\\\"),
            0x20..=0x7e => quoted.push(char::from(byte)),
            _ => {
                quoted.push('\\');
                quoted.push(char::from(b'0' + ((byte >> 6) & 0o7)));
                quoted.push(char::from(b'0' + ((byte >> 3) & 0o7)));
                quoted.push(char::from(b'0' + (byte & 0o7)));
            }
        }
    }
    quoted.push('"');
    quoted
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_accepts_the_restore_status_optional_attribute() {
        let values = vec![OptionalObjectAttributes::from_static(
            OptionalObjectAttributes::RESTORE_STATUS,
        )];

        assert!(supported_list_attributes(Some(&values)));
    }
}
