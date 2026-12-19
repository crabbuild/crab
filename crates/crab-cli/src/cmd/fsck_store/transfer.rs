//! Offline transfer and in-place writer handoff of the external dependencies of a captured Git repository.

use super::{MAX_FSCK_CAPSULE_BYTES, MAX_FSCK_FRONTIER_BYTES, catalog, scan_capsule_git};
use crate::core::{
    error::{CrabError, Result, check_cancelled},
    output::emit_json,
};
use crab_coordination::{PublicationHandoff, PublicationRoot, retain_for_handoff};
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

#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum Live {
    /// Copy and verify dependencies while the current publisher remains active.
    Prepare,
    /// Catch up and atomically switch writers after checking the destination is ready.
    Activate,
    /// Inspect the durable writer binding after an interrupted operation.
    Status,
}

/// Copy large files between storage roots controlled by the same operator.
/// Without --live, first stop writers and GC and restore matching Git snapshots.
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
    /// In-place handoff only. Both roots must address the same physical Git repository.
    #[arg(long, value_enum)]
    live: Option<Live>,
    /// Current writer generation from --live prepare. Required for activation.
    #[arg(long, requires = "live", required_if_eq("live", "activate"))]
    generation: Option<uuid::Uuid>,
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

async fn snapshot(layout: &StoreLayout<Store>) -> Result<String> {
    // Per-ref transactions can advance without changing the checkpoint root.
    let root = crab_metadata::capsule_protocol::load_root(layout).await?;
    let current = capsule_protocol::read_activity_from_root(layout, &root).await?;
    Ok(current.state_digest().to_owned())
}

async fn require_snapshot(layout: &StoreLayout<Store>, expected: &str) -> Result<()> {
    if snapshot(layout).await? != expected {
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
        let report = if let Some(phase) = self.live {
            if !same_repo
                || ![source.global_prefix(), target.global_prefix()].contains(&GLOBAL_PREFIX)
            {
                return Err(CrabError::Protocol(
                    "live handoff requires the same bucket and physical repository, with one unscoped bucket root".into(),
                ));
            }
            if (phase == Live::Activate) != self.generation.is_some() {
                return Err(CrabError::Protocol(
                    "supply --generation only for live activation".into(),
                ));
            }
            if phase == Live::Status {
                let current =
                    PublicationRoot::load(source.store().inner(), source.repo_prefix()).await?;
                let root = current
                    .ok_or_else(|| CrabError::Protocol("repository is not enrolled".into()))?;
                if self.json {
                    return emit_json(
                        "storage.copy-content",
                        "1.0",
                        serde_json::json!({
                            "active_root": root.global(), "generation": root.generation(),
                        }),
                    );
                }
                println!(
                    "Active root: {}\nGeneration: {}",
                    root.global(),
                    root.generation()
                );
                return Ok(());
            }
            // Hold both content domains through the final CAS. The repository
            // claim alone must be released before exclusive admission.
            retain_for_handoff(
                source.store().inner(),
                &[source.global_prefix(), target.global_prefix()],
                cancel,
                async |scoped| live_copy(&source, &target, self.generation, &scoped).await,
            )
            .await?
        } else {
            let report =
                Box::pin(copy_snapshot(&source, &target, same_repo, shared, cancel)).await?;
            require_snapshot(&source, &report.state_digest).await?;
            if !same_repo {
                require_snapshot(&target, &report.state_digest).await?;
            }
            check_cancelled(cancel)?;
            report
        };
        if self.json {
            return emit_json("storage.copy-content", "1.0", &report);
        }
        println!(
            "Snapshot {}\nXet objects: {} ({} created)\nLFS objects: {} ({} uploaded)",
            report.state_digest,
            report.xet_objects,
            report.xet_created,
            report.lfs_objects,
            report.lfs_uploaded
        );
        if let (Some(active), Some(generation)) = (report.active_root, report.generation) {
            println!("Active root: {active}\nGeneration: {generation}");
        }
        Ok(())
    }
}

#[derive(serde::Serialize)]
struct Report {
    state_digest: String,
    xet_objects: u64,
    xet_created: u64,
    lfs_objects: usize,
    lfs_uploaded: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    active_root: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    generation: Option<uuid::Uuid>,
}

async fn live_copy(
    source: &StoreLayout<Store>,
    target: &StoreLayout<Store>,
    generation: Option<uuid::Uuid>,
    cancel: &CancellationToken,
) -> Result<Report> {
    let store = source.store().inner();
    let repo = source.repo_prefix();
    let mut created = 0;
    // A new transaction can land while we verify history. Bound catch-up
    // passes so a continuously busy source never causes unbounded rescans.
    for _ in 0..3 {
        check_cancelled(cancel)?;
        let (previous, mut report) = retain_for_handoff(store, &[repo], cancel, async |scoped| {
            let previous = PublicationRoot::load(store, repo).await?;
            if previous
                .as_ref()
                .is_some_and(|root| root.global() != source.global_prefix())
                || generation.is_some()
                    && previous.as_ref().map(PublicationRoot::generation) != generation
            {
                return Err(CrabError::Protocol(
                    "publication root or generation changed; inspect --live status".into(),
                ));
            }
            let report = Box::pin(copy_snapshot(source, target, true, false, &scoped)).await?;
            check_cancelled(&scoped)?;
            Ok::<_, CrabError>((previous, report))
        })
        .await?;
        created += report.xet_created;
        check_cancelled(cancel)?;
        let gate = acquire_gate(source, cancel).await?;
        let current = snapshot(source).await;
        if cancel.is_cancelled() || current.as_ref().ok() != Some(&report.state_digest) {
            gate.abort().await?;
            check_cancelled(cancel)?;
            current?;
            continue;
        }
        let active = match (generation, previous) {
            (None, Some(root)) => {
                // Preparation can be repeated without invalidating the live generation.
                let observed = PublicationRoot::load(store, repo).await;
                gate.abort().await?;
                if observed?.as_ref() != Some(&root) {
                    return Err(CrabError::Protocol(
                        "publication authority changed during preparation".into(),
                    ));
                }
                root
            }
            (None, None) => gate.commit(None, source.global_prefix()).await?,
            (Some(_), prior) => gate.commit(prior.as_ref(), target.global_prefix()).await?,
        };
        report.xet_created = created;
        report.active_root = Some(active.global().to_owned());
        report.generation = Some(active.generation());
        return Ok(report);
    }
    Err(CrabError::Protocol(
        "repository advanced during three verification passes; retry the live handoff".into(),
    ))
}

async fn acquire_gate(
    source: &StoreLayout<Store>,
    cancel: &CancellationToken,
) -> Result<PublicationHandoff> {
    for attempt in 0..8 {
        check_cancelled(cancel)?;
        match PublicationHandoff::acquire(source.store().inner(), source.repo_prefix()).await {
            Ok(gate) => return Ok(gate),
            Err(crab_coordination::CoordinationError::GcFenceHeld { sweep: false, .. })
                if attempt < 7 =>
            {
                tokio::time::sleep(std::time::Duration::from_millis(125 << attempt.min(4))).await;
            }
            Err(error) => return Err(error.into()),
        }
    }
    Err(CrabError::Protocol("repository is busy".into()))
}

async fn copy_snapshot(
    source: &StoreLayout<Store>,
    target: &StoreLayout<Store>,
    same_repo: bool,
    shared: bool,
    cancel: &CancellationToken,
) -> Result<Report> {
    let root = crab_metadata::capsule_protocol::load_root(source).await?;
    let view = Box::pin(capsule_protocol::open_git_view_from_root(
        source,
        root,
        CapsuleReadLimits {
            max_capsule_bytes: MAX_FSCK_CAPSULE_BYTES,
            max_frontier_bytes: MAX_FSCK_FRONTIER_BYTES,
        },
    ))
    .await?;
    let digest = view.state_digest();
    if !same_repo {
        require_snapshot(target, &digest).await?;
    }
    let lookup =
        view.pointer_catalog_lookup(source, crab_metadata::capsule_protocol::MAX_CATALOG_BYTES)?;
    let (_, scan) = scan_capsule_git(source, &view, cancel).await?;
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
        layout: target,
        cancel,
        required,
        shared,
        created: 0,
        checked: 0,
    };
    catalog::check_objects(source, &view, &lookup, Some(&mut xet)).await?;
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
    Ok(Report {
        state_digest: digest,
        xet_objects: xet.checked,
        xet_created: xet.created,
        lfs_objects: objects.len(),
        lfs_uploaded: uploaded,
        active_root: None,
        generation: None,
    })
}
