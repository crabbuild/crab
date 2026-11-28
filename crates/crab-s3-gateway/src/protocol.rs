//! S3 semantics shared by every surface that serves Crab repositories over S3.
//!
//! The gateway and `crab-server` answer conditions, listings, and unsupported
//! extensions with these rules, so one key behaves the same on both.

use std::time::{Duration, UNIX_EPOCH};

use bytes::Bytes;
use s3s::{
    S3Result,
    dto::{
        DeleteObjectInput, ETag, ETagCondition, EncodingType, GetObjectInput, HeadObjectInput,
        ListObjectsV2Input, OptionalObjectAttributes, OptionalObjectAttributesList, PutObjectInput,
        StorageClass, Timestamp,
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
