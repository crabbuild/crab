//! Owners, repositories, branches, and files as S3 listings.
//!
//! A bucket lists one folder per readable repository, a repository one folder
//! per branch, and a branch its files in key order. Above the branch level a
//! listing always answers folders: an unbounded walk of every branch of every
//! repository is not a meaningful S3 result.

use std::{
    collections::BTreeMap,
    time::{Duration, UNIX_EPOCH},
};

use axum::response::IntoResponse;
use bytes::Bytes;
use crab_remote_git::{OperationKind, Revision, TreeListingItem};
use crab_s3_gateway::{namespace, protocol};
use futures_util::{StreamExt, TryStreamExt};
use s3s::{
    S3Request, S3Response, S3Result,
    dto::{
        Bucket, CommonPrefix, ETag, ListBucketsInput, ListBucketsOutput, ListObjectsV2Input,
        ListObjectsV2Output, Object, ObjectStorageClass, Timestamp,
    },
    s3_error,
};

use super::{REGION, Tenants, busy, principal, read_error, response_error};
use crate::{
    api::{catalog::visible_matching, read_admission},
    auth::Principal,
    repository::Repository,
};

const MAX_KEYS: i32 = 1000;
const MAX_BUCKETS: usize = 10_000;
// Size lookups for one page share its operation; bound their concurrency.
const SIZE_LOOKUPS: usize = 16;

/// One listing page in key order.
#[derive(Default)]
struct Page {
    contents: Vec<Object>,
    prefixes: Vec<String>,
    truncated: bool,
    /// The last key of a truncated page, which continues the listing.
    next: Option<String>,
}

impl Page {
    fn folders(keys: Vec<String>, truncated: bool) -> Self {
        Self {
            next: truncated.then(|| keys.last().cloned()).flatten(),
            prefixes: keys,
            truncated,
            contents: Vec::new(),
        }
    }

    fn output(
        self,
        req: &S3Request<ListObjectsV2Input>,
        max_keys: i32,
        url_encode: bool,
    ) -> S3Result<ListObjectsV2Output> {
        let key_count = i32::try_from(self.contents.len() + self.prefixes.len())
            .map_err(|_| s3_error!(InternalError))?;
        let contents: Vec<_> = self
            .contents
            .into_iter()
            .map(|object| Object {
                key: protocol::encode_list_option(object.key, url_encode),
                ..object
            })
            .collect();
        let prefixes: Vec<_> = self
            .prefixes
            .into_iter()
            .map(|prefix| CommonPrefix {
                prefix: Some(protocol::encode_list_value(&prefix, url_encode)),
            })
            .collect();
        Ok(ListObjectsV2Output {
            name: Some(req.input.bucket.clone()),
            prefix: protocol::encode_list_option(req.input.prefix.clone(), url_encode),
            max_keys: Some(max_keys),
            key_count: Some(key_count),
            continuation_token: req.input.continuation_token.clone(),
            next_continuation_token: self.truncated.then_some(self.next).flatten(),
            is_truncated: Some(self.truncated),
            contents: (!contents.is_empty()).then_some(contents),
            common_prefixes: (!prefixes.is_empty()).then_some(prefixes),
            delimiter: protocol::encode_list_option(req.input.delimiter.clone(), url_encode),
            encoding_type: req.input.encoding_type.clone(),
            start_after: protocol::encode_list_option(req.input.start_after.clone(), url_encode),
            ..Default::default()
        })
    }
}

/// Whether an owner's address is a valid S3 bucket name. One- and
/// two-character handles are not, so they are not reachable as buckets.
fn bucket_name(owner: &str) -> bool {
    (3..=63).contains(&owner.len())
        && owner
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        && !owner.starts_with('-')
        && !owner.ends_with('-')
}

/// The part of `after` that falls inside `base`, `None` when it precedes
/// `base`, or `Err(())` when it follows every key under `base`.
fn after_within<'a>(after: Option<&'a str>, base: &str) -> Result<Option<&'a str>, ()> {
    let Some(after) = after else {
        return Ok(None);
    };
    match after.strip_prefix(base) {
        Some(rest) => Ok(Some(rest)),
        None if after < base => Ok(None),
        None => Err(()),
    }
}

/// The size an S3 client reads for a listed blob: the stored content's size
/// for Git LFS and Crab pointers.
async fn logical_size(
    snapshot: &crab_remote_git::RemoteGitSnapshot,
    item: &TreeListingItem,
    operation: &crab_remote_git::OperationContext,
) -> crab_remote_git::Result<Option<u64>> {
    let TreeListingItem::Blob(entry) = item else {
        return Ok(None);
    };
    let metadata = snapshot.blob_metadata(&entry.path, operation).await?;
    Ok(Some(metadata.logical_size.unwrap_or(metadata.git_size)))
}

impl Tenants {
    /// Lists the owners whose repositories the account is granted. Public
    /// repositories never make another owner one of its buckets.
    pub(super) async fn buckets(
        &self,
        req: S3Request<ListBucketsInput>,
    ) -> S3Result<S3Response<ListBucketsOutput>> {
        let limit = match req.input.max_buckets {
            Some(value) if (1..=MAX_BUCKETS as i32).contains(&value) => {
                usize::try_from(value).map_err(|_| s3_error!(InvalidArgument))?
            }
            Some(_) => return Err(s3_error!(InvalidArgument)),
            None => MAX_BUCKETS,
        };
        let principal = principal(&req)?;
        if req
            .input
            .bucket_region
            .as_deref()
            .is_some_and(|region| region != REGION)
        {
            return Ok(S3Response::new(ListBucketsOutput::default()));
        }
        let _admission = read_admission::acquire_metadata(&self.server).map_err(|_| busy())?;
        let visible = visible_matching(&self.server, &principal, None, |_| true)
            .await
            .map_err(|error| response_error(error.into_response()))?;
        let visible = self.s3_visible(visible).await?;
        let mut owners = BTreeMap::<String, Option<u64>>::new();
        for visible in &visible {
            let owner = &visible.repository.config.owner;
            if !bucket_name(owner)
                || req
                    .input
                    .prefix
                    .as_deref()
                    .is_some_and(|prefix| !owner.starts_with(prefix))
                || req
                    .input
                    .continuation_token
                    .as_deref()
                    .is_some_and(|token| owner.as_str() <= token)
            {
                continue;
            }
            // A bucket was created when its oldest visible repository was.
            let created = owners.entry(owner.clone()).or_insert(visible.created_at_ms);
            *created = match (*created, visible.created_at_ms) {
                (Some(left), Some(right)) => Some(left.min(right)),
                (left, right) => left.or(right),
            };
        }
        let truncated = owners.len() > limit;
        let buckets: Vec<_> = owners
            .into_iter()
            .take(limit)
            .map(|(name, created)| Bucket {
                name: Some(name),
                creation_date: Some(Timestamp::from(
                    UNIX_EPOCH + Duration::from_millis(created.unwrap_or(0)),
                )),
                bucket_region: Some(REGION.to_owned()),
            })
            .collect();
        let continuation_token = truncated
            .then(|| buckets.last().and_then(|bucket| bucket.name.clone()))
            .flatten();
        Ok(S3Response::new(ListBucketsOutput {
            buckets: Some(buckets),
            continuation_token,
            prefix: req.input.prefix,
            ..Default::default()
        }))
    }

    /// A bucket exists when the account can read one of its owner's
    /// repositories, public ones included.
    pub(super) async fn require_bucket<T>(&self, req: &S3Request<T>, bucket: &str) -> S3Result<()> {
        let mut reader = principal(req)?;
        reader.allow_public_reads();
        let _admission = read_admission::acquire_metadata(&self.server).map_err(|_| busy())?;
        let visible = visible_matching(&self.server, &reader, None, |repository| {
            repository.config.owner == bucket
        })
        .await
        .map_err(|error| response_error(error.into_response()))?;
        if self.s3_visible(visible).await?.is_empty() {
            return Err(s3_error!(NoSuchBucket));
        }
        Ok(())
    }

    /// Re-admit every disclosed repository after the catalog scan. This also
    /// enforces the governing organization's current S3 switch.
    async fn s3_visible(
        &self,
        visible: Vec<crate::api::catalog::VisibleRepository>,
    ) -> S3Result<Vec<crate::api::catalog::VisibleRepository>> {
        let checked: Vec<_> = futures_util::stream::iter(visible)
            .map(|mut visible| async move {
                let original = &visible.repository;
                let (current, principal) = match self
                    .admit(
                        &visible.principal,
                        &original.config.owner,
                        &original.config.name,
                    )
                    .await
                {
                    Ok(Some(admitted)) => admitted,
                    Ok(None) => return Ok(None),
                    Err(error) if error.code() == &s3s::S3ErrorCode::AccessDenied => {
                        return Ok(None);
                    }
                    Err(error) => return Err(error),
                };
                if current.id != original.id || current.ownership_epoch != original.ownership_epoch
                {
                    return Ok(None);
                }
                visible.principal = principal;
                Ok::<_, s3s::S3Error>(Some(visible))
            })
            .buffered(SIZE_LOOKUPS)
            .try_collect()
            .await?;
        Ok(checked.into_iter().flatten().collect())
    }

    pub(super) async fn objects(
        &self,
        req: S3Request<ListObjectsV2Input>,
    ) -> S3Result<S3Response<ListObjectsV2Output>> {
        protocol::reject_list_extensions(&req.input)?;
        let url_encode = protocol::list_url_encoding(req.input.encoding_type.as_ref())?;
        let max_keys = req.input.max_keys.unwrap_or(MAX_KEYS);
        if max_keys < 0 {
            return Err(s3_error!(InvalidArgument));
        }
        let max_keys = max_keys.min(MAX_KEYS);
        let limit = usize::try_from(max_keys).map_err(|_| s3_error!(InvalidArgument))?;
        if limit == 0 {
            return Ok(S3Response::new(
                Page::default().output(&req, max_keys, url_encode)?,
            ));
        }
        let principal = principal(&req)?;
        let _admission = read_admission::acquire_metadata(&self.server).map_err(|_| busy())?;
        let prefix = req.input.prefix.as_deref().unwrap_or("");
        let after = req
            .input
            .continuation_token
            .as_deref()
            .or(req.input.start_after.as_deref());
        let delimiter = req
            .input
            .delimiter
            .as_deref()
            .filter(|delimiter| !delimiter.is_empty())
            .map(|_| b'/');
        let page = match prefix.split_once('/') {
            None => {
                self.repositories(&principal, &req.input.bucket, prefix, after, limit)
                    .await?
            }
            Some((name, rest)) => match self.admit(&principal, &req.input.bucket, name).await? {
                Some((repository, reader)) => {
                    let page = self
                        .repository_keys(&repository, name, rest, after, delimiter, limit)
                        .await?;
                    self.recheck_source(&reader, &repository).await?;
                    page
                }
                None => Page::default(),
            },
        };
        Ok(S3Response::new(page.output(&req, max_keys, url_encode)?))
    }

    /// One folder per repository of `owner` the account can read.
    async fn repositories(
        &self,
        principal: &Principal,
        owner: &str,
        prefix: &str,
        after: Option<&str>,
        limit: usize,
    ) -> S3Result<Page> {
        let mut reader = principal.clone();
        reader.allow_public_reads();
        let visible = visible_matching(&self.server, &reader, None, |repository| {
            repository.config.owner == owner
        })
        .await
        .map_err(|error| response_error(error.into_response()))?;
        let visible = self.s3_visible(visible).await?;
        if visible.is_empty() {
            return Err(s3_error!(NoSuchBucket));
        }
        let mut keys: Vec<_> = visible
            .iter()
            .map(|visible| format!("{}/", visible.repository.config.name))
            .filter(|key| key.starts_with(prefix) && after.is_none_or(|after| key.as_str() > after))
            .collect();
        keys.sort_unstable();
        keys.dedup();
        let truncated = keys.len() > limit;
        keys.truncate(limit);
        Ok(Page::folders(keys, truncated))
    }

    /// Branch folders, or a branch's files, below one repository.
    async fn repository_keys(
        &self,
        repository: &Repository,
        name: &str,
        rest: &str,
        after: Option<&str>,
        delimiter: Option<u8>,
        limit: usize,
    ) -> S3Result<Page> {
        let base = format!("{name}/");
        let Ok(after) = after_within(after, &base) else {
            return Ok(Page::default());
        };
        let cancellation = self.server.cancellation.child_token();
        let _cancel_on_drop = cancellation.clone().drop_guard();
        let git = match repository.revalidate(&self.server, &cancellation).await {
            Ok(opened) => opened.git,
            // A repository without commits has no branches to list yet.
            Err(crate::Error::Remote(error))
                if matches!(
                    crate::api::revalidation::shared_cause(&error),
                    crab_remote_git::Error::EmptyRepository
                ) =>
            {
                return Ok(Page::default());
            }
            Err(error) => {
                return Err(response_error(
                    crate::api::ApiError::from(error).into_response(),
                ));
            }
        };
        let Some((encoded_ref, _)) = rest.split_once('/') else {
            let (keys, truncated) =
                protocol::select_ref_keys(&git.refs().entries, rest, after, limit);
            let keys = keys.into_iter().map(|key| format!("{base}{key}")).collect();
            return Ok(Page::folders(keys, truncated));
        };
        let Some((reference, path_prefix)) =
            namespace::listing_reference(rest).map_err(protocol::namespace_error)?
        else {
            return Ok(Page::default());
        };
        let base = format!("{base}{encoded_ref}/");
        let Ok(after) = after_within(after, &format!("{encoded_ref}/")) else {
            return Ok(Page::default());
        };
        let revision = Revision::parse(&reference).map_err(read_error)?;
        if let Revision::Reference(name) = &revision
            && git.refs().find(name).is_none()
        {
            return Ok(Page::default());
        }
        let operation = git
            .operation(OperationKind::Repository, &cancellation)
            .await
            .map_err(read_error)?;
        let listed = async {
            let snapshot = git.snapshot(&revision, &operation).await?;
            let commit = snapshot.commit(&operation).await?;
            let listing = protocol::list_visible_tree_blobs(
                &snapshot,
                Bytes::copy_from_slice(path_prefix.as_bytes()),
                after.map(|after| Bytes::copy_from_slice(after.as_bytes())),
                delimiter,
                limit,
                &operation,
            )
            .await?;
            let lookups: Vec<_> = listing
                .items
                .iter()
                .map(|item| logical_size(&snapshot, item, &operation))
                .collect();
            let sizes: Vec<_> = futures_util::stream::iter(lookups)
                .buffered(SIZE_LOOKUPS)
                .try_collect()
                .await?;
            Ok((commit.committer.seconds, listing, sizes))
        }
        .await;
        let (seconds, listing, sizes) = operation.finish(listed).await.map_err(read_error)?;
        let modified = protocol::timestamp(seconds)?;
        let mut page = Page {
            truncated: listing.has_more,
            ..Page::default()
        };
        for (item, size) in listing.items.into_iter().zip(sizes) {
            // Listed paths are addressable keys, which are UTF-8.
            let path = std::str::from_utf8(item.path()).map_err(|_| s3_error!(InternalError))?;
            let key = format!("{base}{path}");
            page.next = Some(key.clone());
            match item {
                TreeListingItem::CommonPrefix(_) => page.prefixes.push(key),
                TreeListingItem::Blob(entry) => page.contents.push(Object {
                    key: Some(key),
                    e_tag: Some(ETag::Strong(entry.oid.to_string())),
                    last_modified: Some(modified.clone()),
                    size: size.and_then(|size| i64::try_from(size).ok()),
                    storage_class: Some(ObjectStorageClass::from_static(
                        ObjectStorageClass::STANDARD,
                    )),
                    ..Default::default()
                }),
            }
        }
        Ok(page)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_valid_bucket_names_are_owners() {
        for owner in [
            "acme",
            "abc",
            "user-0123456789abcdef0123456789abcdef",
            "local",
        ] {
            assert!(bucket_name(owner), "{owner}");
        }
        for owner in [
            "ab",
            "a",
            "Acme",
            "-acme",
            "acme-",
            "acme_corp",
            &"a".repeat(64),
        ] {
            assert!(!bucket_name(owner), "{owner}");
        }
    }

    #[test]
    fn continuations_resume_inside_their_repository_only() {
        assert_eq!(after_within(None, "data/"), Ok(None));
        assert_eq!(after_within(Some("data/main/"), "data/"), Ok(Some("main/")));
        assert_eq!(after_within(Some("code/"), "data/"), Ok(None));
        assert_eq!(after_within(Some("docs/"), "data/"), Err(()));
    }
}
