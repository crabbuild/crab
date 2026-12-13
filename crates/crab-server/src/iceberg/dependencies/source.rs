//! One observation per physical path in a verification. Provider versions
//! only authorize reuse on the same transport, never across routed prefixes.

use std::ops::Range;

use bytes::Bytes;
use crab_storage::{ETag, Store};
use object_store::{ObjectMeta, path::Path};
use tokio::sync::OnceCell;

use super::{CatalogError, invalid, load_error};

// A suspended S3 bucket can overwrite the object with version "null".
pub(super) fn immutable(version: &str) -> bool {
    !version.trim().is_empty() && !version.trim().eq_ignore_ascii_case("null")
}

pub(super) struct Source {
    path: Path,
    pub(super) size: u64,
    target: Option<[u8; 32]>,
    observed: OnceCell<ETag>,
}

impl Source {
    pub(super) fn new(store: &Store, path: Path, size: u64) -> Self {
        Self {
            target: store.read_prefix_target_identity(&path).copied(),
            path,
            size,
            observed: OnceCell::new(),
        }
    }

    pub(super) fn binding(&self) -> Option<(&str, &[u8; 32])> {
        Some((self.path.as_ref(), self.target.as_ref()?))
    }

    pub(super) fn version(&self) -> Option<&str> {
        self.target?;
        self.observed
            .get()?
            .version
            .as_deref()
            .filter(|v| immutable(v))
    }

    fn identity(&self, location: &str, meta: ObjectMeta) -> Result<ETag, CatalogError> {
        if meta.size != self.size {
            return Err(invalid(
                location,
                "Object size differs from Iceberg metadata",
            ));
        }
        Ok(ETag {
            e_tag: meta.e_tag,
            version: meta.version,
        })
    }

    // Only probe the provider on a candidate hit. Parallel vectors that
    // share a Puffin file also share this HEAD or an earlier range result.
    pub(super) async fn matches(
        &self,
        store: &Store,
        location: &str,
        version: &str,
    ) -> Result<bool, CatalogError> {
        self.observed
            .get_or_try_init(|| async {
                let meta = store
                    .head(&self.path)
                    .await
                    .map_err(|e| load_error(location, e))?;
                self.identity(location, meta)
            })
            .await?;
        Ok(self.version() == Some(version))
    }

    pub(super) async fn read(
        &self,
        store: &Store,
        location: &str,
        range: Range<u64>,
    ) -> Result<Bytes, CatalogError> {
        let len = range.end - range.start;
        let (bytes, identity) = if range == (0..self.size) {
            store
                .get_with_etag_bounded(&self.path, self.size)
                .await
                .map_err(|e| load_error(location, e))?
        } else {
            // A HEAD before and after cannot establish the generation
            // that supplied the bytes between those calls.
            let (bytes, meta) = store
                .range_get_with_meta(&self.path, range)
                .await
                .map_err(|e| load_error(location, e))?;
            (bytes, self.identity(location, meta)?)
        };
        if bytes.len() as u64 != len {
            return Err(invalid(location, "Truncated Iceberg file"));
        }
        let prior = self
            .observed
            .get_or_init(|| async { identity.clone() })
            .await;
        if prior != &identity {
            return Err(invalid(
                location,
                "Iceberg object changed during validation",
            ));
        }
        Ok(bytes)
    }
}
