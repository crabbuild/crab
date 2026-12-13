//! Ownership policy for explicit local payload cleanup.

use std::path::{Component, Path};

use tokio_util::sync::CancellationToken;

use crate::CacheError;
use crate::Result;

/// Cleanup totals; retained subtrees are counted once, without inspecting their contents.
#[derive(Debug, Default, serde::Deserialize, serde::Serialize)]
pub struct CacheCleanReport {
    pub files_removed: u64,
    pub bytes_reclaimed: u64,
    pub retained_entries: u64,
    pub busy_entries: u64,
    pub unsafe_entries: u64,
    pub dry_run: bool,
}

/// Remove recognized private cache payloads, preserving live, unknown, and busy state.
///
/// Dry runs report eligible files without changing filesystem contents. Missing
/// roots remain missing. Cancellation waits for the worker to stop deleting.
pub async fn clean_cache(
    root: &Path,
    dry_run: bool,
    cancel: &CancellationToken,
) -> Result<CacheCleanReport> {
    run_cleanup(root, dry_run, cancel, |pinned, root, dry_run, cancel| {
        let mut removal =
            crate::catalog::PayloadRemoval::open(Some(pinned), root, Path::new(""), dry_run)?;
        pinned.clean(dry_run, cancel, &mut |relative, operation| {
            removal.clean(relative, operation)
        })
    })
    .await
}

async fn run_cleanup(
    root: &Path,
    dry_run: bool,
    cancel: &CancellationToken,
    clean: fn(
        &crate::private_fs::PinnedRoot,
        &Path,
        bool,
        &CancellationToken,
    ) -> Result<CacheCleanReport>,
) -> Result<CacheCleanReport> {
    let root = root.to_owned();
    crate::private_fs::run_blocking(cancel, move |cancel| {
        let pinned = match crate::private_fs::PinnedRoot::open(&root) {
            Ok(pinned) => pinned,
            Err(CacheError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(CacheCleanReport {
                    dry_run,
                    ..Default::default()
                });
            }
            Err(error) => return Err(error),
        };
        // Directory owners protect mutable mirror workspaces; payload locks
        // protect individual fills/readers. Retain both through deletion, but
        // keep previews read-only and never use the recursive cleanup method.
        let _directory_owner = if dry_run {
            None
        } else {
            Some(crate::lifecycle::CacheCleanGuard::acquire(&root, cancel)?)
        };
        clean(&pinned, &root, dry_run, cancel)
    })
    .await
}

pub(crate) enum EntryKind {
    Directory,
    Payload,
    Temporary,
    Retain,
}

// Cache namespaces are not recursive deletion authority. Follow only the
// fixed payload layouts; databases, workspaces, profiles, and temporary files
// retain their own lifecycle, even when placed inside a recognized directory.
pub(crate) fn entry_kind(relative: &Path) -> EntryKind {
    let components: Option<Vec<_>> = relative
        .components()
        .map(|component| match component {
            Component::Normal(name) => name.to_str(),
            _ => None,
        })
        .collect();
    let Some(parts) = components else {
        return EntryKind::Retain;
    };
    if parts == ["namespaces"] {
        return EntryKind::Directory;
    }
    let parts = match parts.as_slice() {
        ["namespaces", namespace, payload @ ..] if hex(namespace, 64) => {
            if payload.is_empty() {
                return EntryKind::Directory;
            }
            payload
        }
        ["namespaces", ..] => return EntryKind::Retain,
        parts => parts,
    };
    let kind = match object_entry_kind(parts) {
        EntryKind::Retain => range_entry_kind(parts),
        kind => kind,
    };
    if matches!(kind, EntryKind::Retain)
        && parts.last().is_some_and(|name| name.starts_with(".tmp-"))
    {
        let parent = &parts[..parts.len() - 1];
        if matches!(object_entry_kind(parent), EntryKind::Directory)
            || matches!(range_entry_kind(parent), EntryKind::Directory)
        {
            return EntryKind::Temporary;
        }
    }
    kind
}

pub(crate) fn payload_path(relative: &Path) -> Option<&Path> {
    let mut components = relative.components();
    if components.next() != Some(Component::Normal(std::ffi::OsStr::new("namespaces"))) {
        return Some(relative);
    }
    let Component::Normal(namespace) = components.next()? else {
        return None;
    };
    hex(namespace.to_str()?, 64).then_some(components.as_path())
}

pub(crate) fn object_entry_kind(parts: &[&str]) -> EntryKind {
    match parts {
        [
            "chunks" | "xorbs" | "shards" | "ref-transactions" | "git-packs" | "lfs" | "stages"
            | "capsule-controls" | "manifests" | "hints" | "responses",
        ] => EntryKind::Directory,
        ["hints", "clean-bloom.bin"] => EntryKind::Payload,
        ["manifests", name]
            if [".json", ".etag"].iter().any(|suffix| {
                name.strip_suffix(suffix)
                    .is_some_and(|stem| !stem.is_empty())
            }) =>
        {
            EntryKind::Payload
        }
        [
            "chunks" | "xorbs" | "shards" | "ref-transactions" | "git-packs" | "lfs" | "stages"
            | "capsule-controls",
            prefix,
        ] if hex(prefix, 2) => EntryKind::Directory,
        [
            "chunks" | "xorbs" | "shards" | "ref-transactions" | "git-packs" | "lfs" | "stages"
            | "capsule-controls",
            prefix,
            hash,
        ] if hex(prefix, 2) && hex(hash, 64) && hash.starts_with(prefix) => EntryKind::Payload,
        _ => EntryKind::Retain,
    }
}

pub(crate) fn hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[cfg(feature = "xet-chunk-cache")]
pub(crate) fn range_entry_kind(parts: &[&str]) -> EntryKind {
    let valid_key = |prefix: &str, key: &str| {
        prefix.strip_prefix("r-").is_some_and(|bucket| {
            hex(bucket, 2)
                && key.starts_with(bucket)
                && crate::xet_chunk_cache::decode_range_name(key)
                    .is_some_and(|bytes| bytes.len() >= 32)
        })
    };
    match parts {
        ["chunks", prefix]
            if prefix
                .strip_prefix("r-")
                .is_some_and(|bucket| hex(bucket, 2)) =>
        {
            EntryKind::Directory
        }
        ["chunks", prefix, key] if valid_key(prefix, key) => EntryKind::Directory,
        ["chunks", prefix, key, item]
            if valid_key(prefix, key)
                && crate::xet_chunk_cache::decode_range_item_name(std::ffi::OsStr::new(item))
                    .is_some() =>
        {
            EntryKind::Payload
        }
        _ => EntryKind::Retain,
    }
}

#[cfg(not(feature = "xet-chunk-cache"))]
fn range_entry_kind(_parts: &[&str]) -> EntryKind {
    EntryKind::Retain
}

#[cfg(all(test, unix))]
#[path = "clean_tests.rs"]
mod tests;

#[cfg(all(test, feature = "local-cache"))]
mod namespace_tests {
    use super::*;
    use crate::{CacheCatalog, CacheKey, LocalCache};

    #[tokio::test]
    async fn namespace_cleanup_retires_shared_accounting_and_keeps_unknown_state() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("content");
        crate::ensure_private_cache_directory(&root).unwrap();
        let key = CacheKey::RefTransaction(blake3::hash(b"data"));
        let catalog = CacheCatalog::new(root.clone(), None);
        let mut caches = Vec::new();
        for namespace in ["ab", "cd"] {
            let cache = LocalCache::namespaced(catalog.clone(), &namespace.repeat(32)).unwrap();
            cache.put(&key, b"data").await.unwrap();
            caches.push(cache);
        }
        let retained = root.join("database-query/chunks/user-file");
        crate::private_fs::atomic_write(&root, &retained, b"query state")
            .await
            .unwrap();
        let cancel = CancellationToken::new();
        let before = CacheCatalog::read_only_stats(&root).unwrap();
        let preview = clean_cache(&root, true, &cancel).await.unwrap();
        assert_eq!((preview.files_removed, preview.bytes_reclaimed), (2, 8));
        assert_eq!(CacheCatalog::read_only_stats(&root).unwrap(), before);
        for cache in &caches {
            assert!(cache.contains(&key).await);
            assert!(!cache.root().join(".catalog.sqlite").exists());
        }
        let report = clean_cache(&root, false, &cancel).await.unwrap();
        assert_eq!((report.files_removed, report.bytes_reclaimed), (2, 8));
        assert_eq!(CacheCatalog::read_only_stats(&root).unwrap().entries, 0);
        for cache in &caches {
            assert!(!cache.contains(&key).await);
        }
        assert_eq!(std::fs::read(retained).unwrap(), b"query state");
    }

    #[tokio::test]
    async fn cleanup_preserves_live_catalog_leases() {
        for namespaced in [false, true] {
            let directory = tempfile::tempdir().unwrap();
            let root = directory.path().join("content");
            crate::ensure_private_cache_directory(&root).unwrap();
            let catalog = CacheCatalog::new(root.clone(), None);
            let cache = if namespaced {
                LocalCache::namespaced(catalog.clone(), &"ab".repeat(32)).unwrap()
            } else {
                LocalCache::new(root.clone())
            };
            let namespace = cache.root().to_owned();
            let hash = blake3::hash(b"data");
            let key = CacheKey::RefTransaction(hash);
            cache.put(&key, b"data").await.unwrap();
            let hex = hash.to_hex();
            let file = namespace
                .join("ref-transactions")
                .join(&hex[..2])
                .join(hex.as_str());
            let lease = catalog.lease(&file).await.unwrap();
            let cancel = CancellationToken::new();
            for dry_run in [true, false] {
                let report = clean_cache(&root, dry_run, &cancel).await.unwrap();
                assert_eq!((report.files_removed, report.busy_entries), (0, 1));
                assert!(cache.contains(&key).await);
            }
            drop(lease);
            let report = clean_cache(&root, false, &cancel).await.unwrap();
            assert_eq!(report.files_removed, 1);
        }
    }
}
