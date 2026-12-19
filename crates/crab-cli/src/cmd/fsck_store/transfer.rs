//! Offline transfer of the external dependencies of a captured Git repository.

use super::{MAX_FSCK_CAPSULE_BYTES, MAX_FSCK_FRONTIER_BYTES, catalog, scan_capsule_git};
use crate::core::{
    error::{CrabError, Result, check_cancelled},
    output::emit_json,
};
use crab_git::url::{ObjectUrl, normalize_repository_bucket, normalize_repository_prefix};
use crab_lfs::{LfsError, LfsObjectStore};
use crab_read::capsule_protocol::{self, CapsuleReadLimits};
use crab_storage::{
    GLOBAL_PREFIX, StaticEnvStoreUrlForm, StaticEnvStoreUrlParts, Store, StoreLayout,
    build_static_env_target_store, static_env_target_selection,
};
use futures_util::{StreamExt, stream};
use std::collections::BTreeMap;
use tokio_util::sync::CancellationToken;

/// Copy large files after restoring the same capsule-v2 snapshot at both locations.
/// Stop writers and GC first. The operator must control both storage roots.
#[derive(clap::Args)]
pub struct CopyContent {
    /// Source bucket URL, or the managed storage.url including its root prefix.
    #[arg(long)]
    from_root: String,
    /// Source repository's physical prefix relative to --from-root.
    #[arg(long)]
    from_prefix: String,
    /// Destination bucket URL, or the managed storage.url including its root prefix.
    #[arg(long)]
    to_root: String,
    /// Destination repository's physical prefix relative to --to-root.
    #[arg(long)]
    to_prefix: String,
    /// Print a structured transfer summary.
    #[arg(long)]
    pub json: bool,
}

fn layout(root: &str, prefix: &str) -> Result<StoreLayout<Store>> {
    let url = ObjectUrl::parse(root)?;
    url.require_raw()?;
    normalize_repository_bucket(&url.bucket)?;
    let selection = static_env_target_selection(
        StaticEnvStoreUrlParts {
            provider: url.cloud,
            form: StaticEnvStoreUrlForm::Raw,
            bucket: &url.bucket,
            prefix: &url.prefix,
        },
        None,
        "",
    )?;
    let repo = normalize_repository_prefix(prefix)?;
    let root = selection.repo_prefix;
    let (repo, global) = if root.is_empty() {
        (repo, GLOBAL_PREFIX.to_owned())
    } else {
        let root = normalize_repository_prefix(&root)?;
        (
            normalize_repository_prefix(&format!("{root}/{repo}"))?,
            format!("{root}/{GLOBAL_PREFIX}"),
        )
    };
    if repo.split('/').any(|part| part == GLOBAL_PREFIX) {
        return Err(CrabError::Protocol(
            "reserved storage prefix in repository path".into(),
        ));
    }
    let store = build_static_env_target_store(selection.target)?;
    Ok(StoreLayout::with_global_prefix(store, repo, global))
}

async fn require_snapshot(layout: &StoreLayout<Store>, expected: &str) -> Result<()> {
    // Per-ref transactions can advance without changing the checkpoint root.
    let root = crab_metadata::capsule_protocol::load_root(layout).await?;
    let current = capsule_protocol::read_activity_from_root(layout, &root).await?;
    if current.state_digest() != expected {
        return Err(CrabError::Protocol(
            "repository snapshots differ or changed during copy; stop writers and restore the same Git snapshot".into(),
        ));
    }
    Ok(())
}

pub(super) struct XetCopy<'a> {
    pub layout: &'a StoreLayout<Store>,
    pub cancel: &'a CancellationToken,
    pub required: BTreeMap<String, u64>,
    pub created: u64,
    pub checked: u64,
    pub shared: bool,
}

impl XetCopy<'_> {
    pub async fn put(
        &mut self,
        missing: Option<object_store::path::Path>,
        body: bytes::Bytes,
    ) -> Result<()> {
        check_cancelled(self.cancel)?;
        self.checked += 1;
        if let Some(path) = missing
            && self
                .layout
                .store()
                .put_if_absent_verified(&path, body)
                .await?
        {
            self.created += 1;
        }
        Ok(())
    }
}

impl CopyContent {
    /// Transfer only catalogued Xet bodies and reachable LFS versions. Never publish refs.
    pub async fn run(&self, cancel: &CancellationToken) -> Result<()> {
        check_cancelled(cancel)?;
        let source = layout(&self.from_root, &self.from_prefix)?;
        let target = layout(&self.to_root, &self.to_prefix)?;
        let same_bucket = source.store().bucket_identity() == target.store().bucket_identity();
        let same_repo = same_bucket && source.repo_prefix() == target.repo_prefix();
        let shared = same_bucket && source.global_prefix() == target.global_prefix();
        if shared && same_repo {
            return Err(CrabError::Protocol(
                "source and destination are identical".into(),
            ));
        }
        let root = crab_metadata::capsule_protocol::load_root(&source).await?;
        let view = Box::pin(capsule_protocol::open_git_view_from_root(
            &source,
            root,
            CapsuleReadLimits {
                max_capsule_bytes: MAX_FSCK_CAPSULE_BYTES,
                max_frontier_bytes: MAX_FSCK_FRONTIER_BYTES,
            },
        ))
        .await?;
        let digest = view.state_digest();
        if !same_repo {
            require_snapshot(&target, &digest).await?;
        }
        let lookup = view
            .pointer_catalog_lookup(&source, crab_metadata::capsule_protocol::MAX_CATALOG_BYTES)?;
        let (_, scan) = scan_capsule_git(&source, &view, cancel).await?;
        // Pointer-shaped text can be explicitly stored as a literal Git blob.
        // Match every other pointer during the existing grouped catalog pass.
        let mut required = BTreeMap::new();
        for batch in scan.pointers.chunks(64) {
            check_cancelled(cancel)?;
            let oids = batch
                .iter()
                .map(|blob| gix_hash::ObjectId::Sha1(blob.oid).to_string())
                .collect::<Vec<_>>();
            let literals = lookup.literals(source.store(), &oids).await?;
            for (blob, oid) in batch.iter().zip(oids) {
                if let Some(size) = literals.get(&oid) {
                    if *size != blob.git_size {
                        return Err(CrabError::Protocol(format!("wrong literal size for {oid}")));
                    }
                    continue;
                }
                let hash = crab_xet::hash::MerkleHash::from(blob.file_hash).hex();
                if let Some(size) = required.insert(hash, blob.size)
                    && size != blob.size
                {
                    return Err(CrabError::Protocol(
                        "conflicting sizes for one native file".into(),
                    ));
                }
            }
        }
        drop(scan.pointers);
        drop(scan.unchecked_blobs);
        let mut objects = BTreeMap::new();
        for blob in scan.lfs_pointers {
            let pointer = blob.pointer;
            if let Some(size) = objects.insert(pointer.oid, pointer.size)
                && size != pointer.size
            {
                return Err(CrabError::Protocol(
                    "conflicting sizes for one LFS object".into(),
                ));
            }
        }

        let mut xet = XetCopy {
            layout: &target,
            cancel,
            required,
            shared,
            created: 0,
            checked: 0,
        };
        catalog::check_objects(&source, &view, &lookup, Some(&mut xet)).await?;
        let upstream = LfsObjectStore::new(source.store().clone(), source.repo_prefix());
        let destination = LfsObjectStore::new(target.store().clone(), target.repo_prefix());
        let mut uploaded = 0_u64;
        for (oid, size) in &objects {
            check_cancelled(cancel)?;
            let verification = tokio::select! {
                () = cancel.cancelled() => return Err(CrabError::Cancelled),
                result = destination.verify_origin(oid, *size) => result,
            };
            match verification {
                Ok(()) => continue,
                Err(LfsError::ObjectMissing { .. }) if !same_repo => {}
                Err(error) => return Err(error.into()),
            }
            let (_, _, bytes) = upstream.get_stream(oid, *size, None).await?;
            // Send cancellation through the stream so the publisher aborts
            // multipart uploads before the command returns.
            let input = stream::unfold(bytes, |mut bytes| async move {
                let next = tokio::select! {
                    biased;
                    () = cancel.cancelled() => Some(Err(LfsError::from(std::io::Error::from(std::io::ErrorKind::Interrupted)))),
                    next = bytes.next() => next,
                };
                next.map(|item| (item, bytes))
            });
            let result = destination
                .put_byte_stream_with_size(oid, *size, input)
                .await;
            check_cancelled(cancel)?;
            result?;
            uploaded += 1;
        }
        require_snapshot(&source, &digest).await?;
        if !same_repo {
            require_snapshot(&target, &digest).await?;
        }
        check_cancelled(cancel)?;
        if self.json {
            return emit_json(
                "storage.copy-content",
                "1.0",
                serde_json::json!({
                    "state_digest": digest, "xet_objects": xet.checked, "xet_created": xet.created,
                    "lfs_objects": objects.len(), "lfs_uploaded": uploaded,
                }),
            );
        }
        println!(
            "Snapshot {digest}\nXet objects: {} ({} created)\nLFS objects: {} ({uploaded} uploaded)",
            xet.checked,
            xet.created,
            objects.len()
        );
        Ok(())
    }
}
