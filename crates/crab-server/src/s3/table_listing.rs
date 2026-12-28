//! Live, decoded S3 key order over an unordered object-store stream.

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use crab_coordination::GcActivity;
use crab_storage::{Store, StoreLayout};
use futures_util::StreamExt;
use object_store::path::Path as ObjectPath;
use s3s::{
    S3Result,
    dto::{ETag, ListObjectsV2Input, Object, ObjectStorageClass, Timestamp},
    s3_error,
};
use std::{
    collections::BTreeMap,
    ops::Bound::{Excluded, Unbounded},
};
use tokio::sync::Mutex;

use super::{
    listing::Page,
    tables::{MAX_KEY_BYTES, attributes, storage_error, table_file},
};

// Only a large walk pays for writer validation, starting on its second
// page. One shared read-ahead window per listener, never one per client.
const READ_AHEAD_THRESHOLD: usize = 10_000;
const WINDOW_BYTES: usize = 64 * 1024 * 1024;

#[derive(Default)]
pub(super) struct Listings {
    window: Mutex<Option<Window>>,
    #[cfg(test)]
    scans: std::sync::atomic::AtomicUsize,
}

struct Window {
    scope: blake3::Hash,
    origin: [u8; 32],
    activity: GcActivity,
    after: String,
    entries: Entries,
}

struct File {
    etag: String,
    modified: Timestamp,
    size: u64,
}

#[derive(Default)]
struct Entries {
    items: BTreeMap<String, Option<File>>,
    bytes: usize,
    overflow: bool,
}

impl Entries {
    fn insert(&mut self, name: String, file: Option<File>, limit: usize, read_ahead: bool) {
        // Budget includes tree nodes and the owned strings. Keep at least
        // one page and its lookahead even when the wider window is full.
        let cost = |key: &String, file: &Option<File>| {
            256 + key.capacity() + file.as_ref().map_or(0, |f| f.etag.capacity())
        };
        if self.items.contains_key(&name) {
            return;
        }
        self.bytes += cost(&name, &file);
        self.items.insert(name, file);
        while self.items.len() > limit + 1 && (!read_ahead || self.bytes > WINDOW_BYTES) {
            if let Some((key, file)) = self.items.pop_last() {
                self.bytes -= cost(&key, &file);
                self.overflow = true;
            }
        }
    }

    fn page(&self, after: &str, limit: usize, key: Option<&blake3::Hash>, large: bool) -> Page {
        let mut page = Page::default();
        let mut items = self.items.range::<str, _>((Excluded(after), Unbounded));
        for (name, file) in items.by_ref().take(limit) {
            page.next = Some(name.clone());
            if let Some(file) = file {
                page.contents.push(Object {
                    key: Some(name.clone()),
                    e_tag: Some(ETag::Strong(file.etag.clone())),
                    last_modified: Some(file.modified.clone()),
                    size: i64::try_from(file.size).ok(),
                    storage_class: Some(ObjectStorageClass::from_static(
                        ObjectStorageClass::STANDARD,
                    )),
                    ..Default::default()
                });
            } else {
                page.prefixes.push(name.clone());
            }
        }
        page.truncated = items.next().is_some() || self.overflow;
        if page.truncated
            && let Some(key) = key
            && let Some(last) = &page.next
        {
            page.next = Some(encode_marker(key.as_bytes(), last, large));
        }
        page
    }
}

impl Listings {
    pub(super) async fn page(
        &self,
        layout: &StoreLayout<Store>,
        input: &ListObjectsV2Input,
        v2: bool,
        limit: usize,
        key: blake3::Hash,
    ) -> S3Result<Page> {
        let continuation = input
            .continuation_token
            .as_deref()
            .map(|token| decode_marker(key.as_bytes(), token))
            .transpose()?;
        if limit == 0 {
            return Ok(Page::default());
        }
        let (after, large) = continuation.as_ref().map_or_else(
            || (input.start_after.as_deref().unwrap_or(""), false),
            |(marker, large)| (marker.as_str(), *large),
        );
        let prefix = input.prefix.as_deref().unwrap_or("");
        let delimiter = input.delimiter.as_deref() == Some("/");
        let root = layout.table_path("");
        let store = layout.store();
        // A routed or unidentified backend cannot prove that its listings
        // share the same writer history. It still gets a fresh sorted page.
        let mut cache = None;
        if large
            && let Some(origin) = store.read_prefix_target_identity(&root)
            && let Ok(mut guard) = self.window.try_lock()
            && let Ok(Some(activity)) =
                GcActivity::observe(store.inner(), layout.repo_prefix()).await
        {
            if let Some(window) = guard.as_ref()
                && window.scope == key
                && window.origin == *origin
                && window.activity == activity
                && after >= window.after.as_str()
                && (!window.entries.overflow
                    || window
                        .entries
                        .items
                        .range::<str, _>((Excluded(after), Unbounded))
                        .nth(limit)
                        .is_some())
            {
                return Ok(window.entries.page(after, limit, Some(&key), true));
            }
            *guard = None;
            cache = Some((guard, *origin, activity));
        }
        let folder = prefix.rsplit_once('/').map_or("", |(folder, _)| folder);
        #[cfg(test)]
        self.scans
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut listed = store.list_stream(&layout.table_path(folder));
        let mut entries = Entries::default();
        let mut scanned = 0usize;
        while let Some(item) = listed.next().await {
            let meta = item.map_err(storage_error)?;
            scanned += 1;
            if scanned.is_multiple_of(1024) {
                tokio::task::yield_now().await;
            }
            let Some(mut name) = listed_key(&root, &meta.location) else {
                continue;
            };
            if !name.starts_with(prefix) || !table_file(&name) {
                continue;
            }
            let folder = delimiter.then(|| name[prefix.len()..].find('/')).flatten();
            if let Some(end) = folder {
                name.truncate(prefix.len() + end + 1);
            }
            if name.as_str() <= after {
                continue;
            }
            let file = if folder.is_none() {
                let (etag, modified) = attributes(&meta)?;
                Some(File {
                    etag,
                    modified,
                    size: meta.size,
                })
            } else {
                None
            };
            entries.insert(name, file, limit, cache.is_some());
        }
        let page = entries.page(
            after,
            limit,
            v2.then_some(&key),
            scanned > READ_AHEAD_THRESHOLD,
        );
        if page.truncated
            && let Some((mut guard, origin, activity)) = cache
        {
            *guard = Some(Window {
                scope: key,
                origin,
                activity,
                after: after.to_owned(),
                entries,
            });
        }
        Ok(page)
    }
}

/// The key a listed object has below the table storage root.
fn listed_key(root: &ObjectPath, location: &ObjectPath) -> Option<String> {
    // Object storage encodes some characters of each segment; keys report
    // the characters their writer sent.
    let segments = location
        .prefix_match(root)?
        .map(|segment| {
            urlencoding::decode(segment.as_ref())
                .ok()
                .map(std::borrow::Cow::into_owned)
        })
        .collect::<Option<Vec<_>>>()?;
    (!segments.is_empty()).then(|| segments.join("/"))
}

fn encode_marker(key: &[u8; 32], marker: &str, large: bool) -> String {
    let mut bytes = vec![u8::from(large)];
    bytes.extend_from_slice(marker.as_bytes());
    bytes.extend_from_slice(blake3::keyed_hash(key, &bytes).as_bytes());
    URL_SAFE_NO_PAD.encode(bytes)
}

fn decode_marker(key: &[u8; 32], token: &str) -> S3Result<(String, bool)> {
    let invalid = || s3_error!(InvalidArgument, "Invalid table continuation token");
    if token.len() > (MAX_KEY_BYTES + 33).div_ceil(3) * 4 {
        return Err(invalid());
    }
    let mut bytes = URL_SAFE_NO_PAD.decode(token).map_err(|_| invalid())?;
    let length = bytes.len().checked_sub(32).ok_or_else(invalid)?;
    let tag: [u8; 32] = bytes[length..].try_into().map_err(|_| invalid())?;
    bytes.truncate(length);
    if blake3::keyed_hash(key, &bytes) != blake3::Hash::from_bytes(tag) {
        return Err(invalid());
    }
    let (&large, marker) = bytes.split_first().ok_or_else(invalid)?;
    Ok((
        std::str::from_utf8(marker)
            .map_err(|_| invalid())?
            .to_owned(),
        large == 1,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn large_live_listing_reuses_one_window_until_a_writer_changes_it() {
        use crab_coordination::GcFenceLease;
        use object_store::{ObjectStoreExt, memory::InMemory};
        use std::{
            sync::{Arc, atomic::Ordering},
            time::Duration,
        };

        let store = Store::new(Arc::new(InMemory::new())).with_target_identity([8; 32]);
        let layout = StoreLayout::new(store.clone(), "test".into());
        let prefix = format!("{}/data/", uuid::Uuid::from_u128(1));
        let writer =
            || GcFenceLease::acquire_writer(store.inner(), "test", Duration::from_secs(90));
        let lease = writer().await.unwrap();
        for i in 0..100_001 {
            let path = layout.table_path(&format!("{prefix}{i:06}"));
            store
                .inner()
                .put(&path, bytes::Bytes::new().into())
                .await
                .unwrap();
        }
        store
            .inner()
            .put(
                &layout.table_path(&format!("{}/other", uuid::Uuid::from_u128(2))),
                bytes::Bytes::new().into(),
            )
            .await
            .unwrap();
        lease.release().await.unwrap();

        let mut input = ListObjectsV2Input::builder()
            .bucket("test".into())
            .build()
            .unwrap();
        input.prefix = Some(prefix.clone());
        let listings = Listings::default();
        let key = blake3::hash(b"listing");
        let mut count = 0;
        let mut resume = None;
        loop {
            let page = listings
                .page(&layout, &input, true, 1000, key)
                .await
                .unwrap();
            assert!(page.contents.len() <= 1000);
            for file in page.contents {
                assert_eq!(file.key.unwrap(), format!("{prefix}{count:06}"));
                count += 1;
            }
            if !page.truncated {
                break;
            }
            if count == 2000 {
                resume = page.next.clone();
            }
            input.continuation_token = page.next;
        }
        assert_eq!(count, 100_001);
        assert_eq!(listings.scans.load(Ordering::Relaxed), 2);
        let lease = writer().await.unwrap();
        let added = format!("{prefix}001999a");
        store
            .inner()
            .put(&layout.table_path(&added), bytes::Bytes::new().into())
            .await
            .unwrap();
        lease.release().await.unwrap();
        input.continuation_token = resume;
        let next = listings.page(&layout, &input, true, 1, key).await.unwrap();
        assert_eq!(next.contents[0].key.as_deref(), Some(added.as_str()));
        assert_eq!(listings.scans.load(Ordering::Relaxed), 3);
    }

    #[test]
    fn table_markers_require_the_original_scope_and_payload() {
        let key = [1; 32];
        let last = "a/☃/%2F/";
        let token = encode_marker(&key, last, true);
        assert_eq!(
            decode_marker(&key, &token).unwrap(),
            (last.to_owned(), true)
        );
        assert!(decode_marker(&[2; 32], &token).is_err());
        assert!(decode_marker(&key, &format!("A{token}")).is_err());
        assert!(decode_marker(&key, &"a".repeat(2048)).is_err());
    }

    #[test]
    fn listed_keys_report_the_characters_written() {
        let root = ObjectPath::from("acme/data/tables");
        let key = "0190f3c1-a2b3-7000-8000-00000000001a/data/name=a%2Fb~c/file.parquet";
        let location = ObjectPath::from(format!("acme/data/tables/{key}"));
        assert_ne!(location.as_ref(), format!("acme/data/tables/{key}"));
        assert_eq!(listed_key(&root, &location).as_deref(), Some(key));
        assert_eq!(listed_key(&root, &root), None);
        assert_eq!(
            listed_key(&root, &ObjectPath::from("acme/data/tablesx/file")),
            None
        );
    }
}
