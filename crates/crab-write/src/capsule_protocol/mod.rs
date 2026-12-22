//! Capsule publication through independently mutable ref heads and transaction records.

use std::{future::Future, pin::Pin, time::Instant};

use bytes::Bytes;
use crab_metadata::capsule_protocol::{
    Capsule, CapsulePointer, CapsuleRefHead, CapsuleRun, CapsuleTransaction, CommittedActivations,
    HistorySegment, HistorySegmentState, LayeredCheckpoint, RefHistory, RepositoryRoot, RootRecord,
    create_root, load_root,
};
use crab_storage::{ETag, StorageError, Store, StoreLayout};
use futures_util::future::try_join_all;
use futures_util::{StreamExt, TryStreamExt};
use object_store::path::Path;

use crate::{Result, WriteError};

pub use crab_metadata::capsule_protocol::RootSnapshot;

// Bound backend admission fanout while retaining exact transaction edit order.
const REF_PREPARATION_CONCURRENCY: usize = 32;
// Matches the provider upload part size; 10,000 parts cover 160 GiB.
const STREAMED_RUN_PART_BYTES: usize = 16 * 1024 * 1024;

#[cfg(test)]
mod publication_scaling_tests;

mod compaction;
use compaction::compact_ref_frontier;
mod format_upgrade;
mod group;
pub use group::{group_activation_id, publish_authorized_group, repair_authorized_group};
mod ref_commit;
pub use format_upgrade::{publish_format_upgrade_checkpoint, upgrade_unborn};

/// Derive the exact object IDs for each capsule Git-pack member.
pub fn capsule_member_oids(capsule: &Capsule) -> Result<Vec<Vec<[u8; 20]>>> {
    capsule
        .git_packs()
        .iter()
        .map(|descriptor| {
            let index = capsule.section_bytes(descriptor.index_section())?;
            let (object_ids, checksum) =
                crab_git::pack_locator::sorted_object_ids_from_index_bytes(&index)?;
            if object_ids.len() as u64 != descriptor.object_count()
                || checksum.to_string() != descriptor.git_checksum()
            {
                return Err(WriteError::CorruptObject {
                    path: "capsule Git pack index".to_owned(),
                    reason: "pack index admission does not match its descriptor".to_owned(),
                });
            }
            object_ids
                .into_iter()
                .map(|object_id| {
                    object_id.as_bytes().try_into().map_err(|_| {
                        WriteError::Internal(
                            "capsule Git object ID is not a SHA-1 value".to_owned(),
                        )
                    })
                })
                .collect()
        })
        .collect()
}

fn run_pointer(run: &CapsuleRun) -> Result<CapsulePointer> {
    Ok(CapsulePointer::new(
        run.hash(),
        run.bytes().len() as u64,
        run.control_offset(),
        run.control_size(),
        run.footer_hash(),
        run.level(),
        run.transaction_ids(),
        run.newest_base_root_digest(),
    )?)
}

/// Build a leaf run with exact admission when its Git indexes are parseable.
///
/// The admission sidecar is an index-probe optimization. A capsule whose
/// index cannot be parsed still uses the canonical run format; readers then
/// fail closed to probing every member rather than changing publication
/// correctness or rejecting an otherwise valid legacy fixture.
pub fn capsule_leaf_run(capsule: Capsule) -> Result<CapsuleRun> {
    leaf_with_history(capsule, RefHistory::default())
}

fn leaf_with_history(capsule: Capsule, history: RefHistory) -> Result<CapsuleRun> {
    let members = match capsule_member_oids(&capsule) {
        Ok(member_oids) => Some(member_oids),
        Err(WriteError::GitLocator(_)) => None,
        Err(error) => return Err(error),
    };
    Ok(CapsuleRun::linked_leaf(capsule, members, history)?)
}

/// Initialize a capsule-protocol repository with one unborn generation-zero root.
pub async fn initialize(
    router: &StoreLayout<Store>,
    repository_id: &str,
    head: &str,
) -> Result<RootSnapshot> {
    initialize_root(router, RepositoryRoot::initial(repository_id, head)?).await
}

/// Create a linked-ref root or return the existing winner without converting it.
/// Callers requesting a specific format must check the winning root.
pub async fn initialize_linked(
    router: &StoreLayout<Store>,
    repository_id: &str,
    head: &str,
) -> Result<RootSnapshot> {
    initialize_root(router, RepositoryRoot::initial_linked(repository_id, head)?).await
}

async fn initialize_root(
    router: &StoreLayout<Store>,
    root: RepositoryRoot,
) -> Result<RootSnapshot> {
    let record = RootRecord::encode(root)?;
    match load_root(router).await {
        Ok(existing) => return Ok(existing),
        Err(crab_metadata::error::MetadataError::Storage {
            source: StorageError::NotFound { .. },
        }) => {}
        Err(error) => return Err(error.into()),
    }
    let prefix =
        object_store::path::Path::from(format!("{}/", router.repo_prefix().trim_end_matches('/')));
    let existing = router.store().list_prefix_bounded(&prefix, 1).await?;
    if !existing.is_some_and(|objects| objects.is_empty()) {
        return match load_root(router).await {
            Ok(root) => Ok(root),
            Err(crab_metadata::error::MetadataError::Storage {
                source: StorageError::NotFound { .. },
            }) => Err(WriteError::CorruptObject {
                path: prefix.to_string(),
                reason: "repository prefix contains data but has no capsule-protocol root; Crab left it unchanged"
                    .to_owned(),
            }),
            Err(error) => Err(error.into()),
        };
    }
    match create_root(router, record).await {
        Ok(created) => Ok(created),
        Err(crab_metadata::error::MetadataError::Storage {
            source: StorageError::StateConflict { .. },
        }) => Ok(load_root(router).await?),
        Err(error) => Err(error.into()),
    }
}

/// Open and verify the checkpoint root used as the base of per-ref state.
pub async fn open_root(router: &StoreLayout<Store>) -> Result<RootSnapshot> {
    Ok(load_root(router).await?)
}

/// Direct Git publication under a transient pin or a revocable head version.
#[must_use]
pub struct PinnedGitRoot {
    pin: Option<crab_coordination::DirectGitPin>,
    grant: Option<BranchGrant>,
    uncertain: std::sync::atomic::AtomicBool,
    receipt: std::sync::OnceLock<Box<DirectReceipt>>,
    recent: compaction::RecentLeaves,
    layout: StoreLayout<Store>,
    root: RootSnapshot,
}

struct BranchGrant {
    name: String,
    nonce: uuid::Uuid,
    scope: String,
    predecessor: Option<ETag>,
}

fn branch_scope(layout: &StoreLayout<Store>, name: &str) -> String {
    let mut hash = blake3::Hasher::new();
    // Copying a head to another bucket or endpoint must not copy authority.
    if let Some(target) = layout.store().target_identity() {
        hash.update(target);
    }
    for key in [layout.repo_prefix(), layout.global_prefix(), name] {
        hash.update(&(key.len() as u64).to_be_bytes());
        hash.update(key.as_bytes());
    }
    hash.finalize().to_hex().to_string()
}

struct DirectReceipt {
    head: CapsuleRefHead,
    etag: ETag,
    leaf: Option<CapsuleRun>,
}

impl PinnedGitRoot {
    /// Capture only after the pin excludes restores, sweeps and publication handoffs.
    pub async fn open(layout: StoreLayout<Store>) -> Result<Option<Self>> {
        Ok(Self::open_with(layout, None, std::future::ready(()))
            .await?
            .map(|(pin, ())| pin))
    }

    /// Overlap an independent ref read with the root read, only after admission.
    pub async fn open_with<T>(
        layout: StoreLayout<Store>,
        branch: Option<&str>,
        capture: impl Future<Output = T>,
    ) -> Result<Option<(Self, T)>> {
        let Some((pin, registered)) = crab_coordination::DirectGitPin::acquire_registered(
            layout.store().inner(),
            layout.repo_prefix(),
            layout.global_prefix(),
            branch,
        )
        .await?
        else {
            return Ok(None);
        };
        let (root, captured) = futures_util::future::join(open_root(&layout), capture).await;
        match root {
            Ok(root) => Ok(Some((
                Self {
                    pin: Some(pin),
                    grant: branch.filter(|_| registered).map(|name| BranchGrant {
                        name: name.to_owned(),
                        nonce: uuid::Uuid::now_v7(),
                        scope: branch_scope(&layout, name),
                        predecessor: None,
                    }),
                    layout,
                    root,
                    uncertain: false.into(),
                    receipt: Default::default(),
                    recent: Default::default(),
                },
                captured,
            ))),
            Err(error) => {
                pin.release().await?;
                Err(error)
            }
        }
    }

    /// Read a revocable branch at origin. The returned authority covers
    /// only this exact head version, never an unconditional or root write.
    pub async fn resume_branch(
        layout: StoreLayout<Store>,
        name: &str,
    ) -> Result<Option<(Self, CapsuleRefHead, ETag)>> {
        let path = layout
            .capsule_ref_head_path(&crab_metadata::capsule_protocol::capsule_ref_name_key(name));
        // An epoch change must revoke the captured head, so these origin
        // reads need no ordering. Absence still requires fresh admission.
        let (head, root) = tokio::join!(layout.store().get_with_etag(&path), open_root(&layout));
        let (body, etag) = match head {
            Ok(pair) => pair,
            Err(StorageError::NotFound { .. }) => return Ok(None),
            Err(source) => return Err(source.into()),
        };
        let head = CapsuleRefHead::decode(&body)?;
        let Some((nonce, scope)) = head.direct_grant() else {
            return Ok(None);
        };
        if head.ref_name() != name || *scope != branch_scope(&layout, name) {
            return Ok(None);
        }
        let root = root?;
        if head.ref_epoch() != root.record().root().ref_epoch() {
            return Ok(None);
        }
        let grant = BranchGrant {
            name: name.to_owned(),
            nonce: *nonce,
            scope: scope.clone(),
            predecessor: Some(etag.clone()),
        };
        Ok(Some((
            Self {
                pin: None,
                grant: Some(grant),
                layout,
                root,
                uncertain: false.into(),
                receipt: Default::default(),
                recent: Default::default(),
            },
            head,
            etag,
        )))
    }

    /// Reuse immutable small runs across one-shot pushes from this checkout.
    pub fn cache_leaves_in(&mut self, git_dir: &std::path::Path) {
        if !self.root.record().root().linked_refs() {
            self.recent.directory = Some(git_dir.to_owned());
        }
    }

    /// Captured epoch. A revoked grant can no longer commit against it.
    pub fn root(&self) -> &RootSnapshot {
        &self.root
    }

    /// Long preparation must switch to renewable admission before uploading.
    pub fn live(&self) -> bool {
        self.pin
            .as_ref()
            .is_none_or(crab_coordination::DirectGitPin::live)
    }

    /// Consume the most recent acknowledged head for an optimistic successor.
    /// Only an exact conditional write can validate it, never a no-op.
    pub fn take_receipt(&mut self) -> Option<(CapsuleRefHead, ETag)> {
        let receipt = self.receipt.take()?;
        if let Some(grant) = &mut self.grant {
            grant.predecessor = Some(receipt.etag.clone());
        }
        self.recent.remember(receipt.leaf);
        Some((receipt.head, receipt.etag))
    }

    /// Return a scheduling hint without consuming the exact successor receipt.
    #[must_use]
    pub fn linked_backlog(&self) -> u64 {
        self.receipt.get().map_or(0, |receipt| {
            receipt.head.visible(&Default::default()).linked_leaf_hint()
        })
    }

    /// Confirm a freshly read stream head when no successor CAS will prove authority.
    pub async fn confirm_observation(&self, name: &str, version: Option<&ETag>) -> Result<()> {
        // A restore can leave the old head readable. Only a live physical pin
        // excludes epoch rotation. A resumed grant also needs its exact version.
        if self.pin.is_some() && self.live() {
            return Ok(());
        }
        verify_ref_epoch(&self.layout, &self.root).await?;
        if self
            .grant
            .as_ref()
            .is_some_and(|grant| grant.name != name || grant.predecessor.as_ref() != version)
        {
            return Err(WriteError::CapsuleRootChanged { path: name.into() });
        }
        Ok(())
    }

    /// Prepare and publish a single direct update without a coordinator leaf.
    /// Restores must drain pins and revoke grants before rotating the ref epoch.
    pub async fn publish(
        &self,
        transaction: &CapsuleTransaction,
        capsule: Capsule,
        captured: &std::collections::BTreeMap<String, Option<(Bytes, ETag)>>,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<()> {
        if cancel.is_cancelled() || !self.live() {
            return Err(WriteError::Cancelled);
        }
        if transaction.edits().len() != 1 || transaction.plan_id().is_some() {
            return Err(WriteError::Internal(
                "expected one unplanned ref update".into(),
            ));
        }
        let (snapshots, run) = prepare_leaf(
            &self.layout,
            &self.root,
            transaction,
            capsule,
            captured,
            Maintenance::Inline,
        )
        .await?;
        let snapshot = snapshots
            .into_iter()
            .next()
            .ok_or_else(|| WriteError::Internal("direct update lost its ref snapshot".into()))?;
        if let Some(grant) = &self.grant
            && (snapshot.head.ref_name() != grant.name
                || transaction.edits()[0].new_oid().is_none()
                || grant.predecessor.as_ref().is_some_and(|etag| {
                    snapshot.etag.as_ref() != Some(etag)
                        || snapshot.head.direct_grant().is_none_or(|(nonce, scope)| {
                            *nonce != grant.nonce || *scope != grant.scope
                        })
                }))
        {
            return Err(WriteError::CapsuleRootChanged {
                path: grant.name.clone(),
            });
        }
        let (mut head, compacted) = build_ref_successor(
            &self.layout,
            snapshot,
            &transaction.edits()[0],
            &transaction.id()?,
            &run_pointer(&run)?,
            Some(&run),
            &self.recent,
        )
        .await?;
        if let Some(grant) = &self.grant {
            head.candidate
                .set_direct_grant(Some((grant.nonce, grant.scope.clone())));
        }
        let leaf = if let Some(compacted) = compacted {
            // Retention mutates a second key. Fence that operation with an
            // ordinary pin and recheck the captured head before touching it.
            let retention = if self.pin.is_none() {
                let pin = crab_coordination::DirectGitPin::acquire(
                    self.layout.store().inner(),
                    self.layout.repo_prefix(),
                    self.layout.global_prefix(),
                )
                .await?
                .ok_or(WriteError::Cancelled)?;
                let name = head.original.head.ref_name();
                let current = read_ref_head(&self.layout, self.root.record().root(), name).await;
                if !current
                    .as_ref()
                    .is_ok_and(|actual| actual.etag == head.original.etag)
                {
                    pin.release().await?;
                    current?;
                    return Err(WriteError::RefChanged {
                        ref_name: name.into(),
                        path: self.layout.repo_prefix().into(),
                    });
                }
                Some(pin)
            } else {
                None
            };
            // Only coordinator repair needs a separate leaf when compaction
            // absorbed it. Byte pressure can instead fold an older prefix.
            let mut runs = vec![compacted];
            if head
                .candidate
                .visible(&Default::default())
                .frontier()
                .iter()
                .any(|pointer| pointer.hash() == run.hash())
            {
                runs.push(run);
            }
            // Both writes protect the new frontier. Drain them before the CAS
            // or pin release, including when either operation fails.
            let (retained, uploaded) = futures_util::future::join(
                retain_sources(&self.layout, &head, self.root.record().root().generation()),
                upload_immutable_runs(&self.layout, runs),
            )
            .await;
            if let Some(retention) = retention {
                retention.release().await?;
            }
            retained?;
            uploaded?;
            None
        } else {
            let path = self.layout.capsule_path(run.hash());
            let bytes = run.bytes().clone();
            if self.grant.is_some() {
                self.layout.store().put_direct_capsule(&path, bytes).await?;
            } else {
                self.layout
                    .store()
                    .put_if_absent_verified(&path, bytes)
                    .await?;
            }
            (!self.root.record().root().linked_refs()).then_some(run)
        };
        if cancel.is_cancelled() || !self.live() {
            return Err(WriteError::Cancelled);
        }
        // A lost CAS response may leave a delayed write in flight. Preserve
        // its pin through quarantine instead of reopening the handoff gate.
        if self
            .uncertain
            .swap(true, std::sync::atomic::Ordering::AcqRel)
        {
            return Err(WriteError::Internal(
                "direct publication is unresolved".into(),
            ));
        }
        let result = commit_single_ref(&self.layout, head).await;
        if !matches!(result, Err(WriteError::CapsuleCommitUncertain { .. })) {
            self.uncertain
                .store(false, std::sync::atomic::Ordering::Release);
        }
        let (head, etag) = result?;
        if !self.live() {
            verify_ref_epoch(&self.layout, &self.root).await?;
        } else {
            let _ = self
                .receipt
                .set(Box::new(DirectReceipt { head, etag, leaf }));
        }
        Ok(())
    }

    /// Release after draining the visibility write, even on rejection.
    pub async fn release(self) -> Result<()> {
        if self.uncertain.into_inner() {
            return Ok(());
        }
        let released = match self.pin {
            Some(pin) => pin.release().await,
            None => Ok(()),
        };
        if let Some(receipt) = self.receipt.into_inner()
            && let Some(leaf) = receipt.leaf
        {
            let index = receipt.head.visible(&Default::default()).frontier().len();
            self.recent.save(index, leaf).await;
        }
        Ok(released?)
    }
}

/// Atomically retarget HEAD without serializing ordinary per-ref publication.
pub async fn retarget_head(
    router: &StoreLayout<Store>,
    base: RootSnapshot,
    expected_head: &str,
    head: &str,
) -> Result<RootSnapshot> {
    let next = base
        .record()
        .root()
        .retarget_head(base.record().digest(), expected_head, head)?;
    let candidate = RootRecord::encode(next)?;
    let root_path = router.capsule_root_path();
    match router
        .store()
        .update(&root_path, candidate.bytes().clone(), base.etag().clone())
        .await
    {
        Ok(etag) => Ok(base.committed_head(candidate, etag)?),
        Err(StorageError::StateConflict { .. }) => Err(WriteError::CapsuleRootChanged {
            path: root_path.to_string(),
        }),
        Err(source) => {
            let verification = open_root(router).await;
            match verification {
                Ok(snapshot) if snapshot.record().digest() == candidate.digest() => Ok(snapshot),
                Ok(snapshot) if snapshot.record().digest() == base.record().digest() => {
                    Err(source.into())
                }
                Ok(_) => Err(WriteError::CapsuleHeadCommitUncertain {
                    head: head.to_owned(),
                    source: Box::new(source),
                    verification: None,
                }),
                Err(verification) => Err(WriteError::CapsuleHeadCommitUncertain {
                    head: head.to_owned(),
                    source: Box::new(source),
                    verification: Some(Box::new(verification)),
                }),
            }
        }
    }
}

/// Publish one verified capsule through independently mutable per-ref heads.
///
/// A single-ref push commits at that ref's head CAS. Multi-ref pushes prepare
/// every head and become visible through one per-attempt transaction-record
/// CAS, so unrelated refs never contend on the repository root.
pub async fn publish(
    router: &StoreLayout<Store>,
    base: RootSnapshot,
    transaction: &CapsuleTransaction,
    capsule: Capsule,
) -> Result<RootSnapshot> {
    let push_ref_head_bases = std::collections::BTreeMap::new();
    publish_with_ref_head_bases(router, base, transaction, capsule, &push_ref_head_bases).await
}

/// Publish using ref-head versions already captured by push admission.
pub async fn publish_with_ref_head_bases(
    router: &StoreLayout<Store>,
    base: RootSnapshot,
    transaction: &CapsuleTransaction,
    capsule: Capsule,
    push_ref_head_bases: &std::collections::BTreeMap<String, Option<(Bytes, ETag)>>,
) -> Result<RootSnapshot> {
    let prepared = prepare_publication_with_ref_head_bases(
        router,
        base,
        transaction,
        capsule,
        push_ref_head_bases,
    )
    .await?;
    publish_prepared(router, prepared).await
}

/// Immutable capsule bytes and exact per-ref successors ready for publication.
#[derive(Debug)]
pub struct PreparedCapsulePublication {
    base: RootSnapshot,
    transaction: CapsuleTransaction,
    run: CapsuleRun,
    refs: Vec<PreparedRefHead>,
}

impl PreparedCapsulePublication {
    /// Largest linked suffix in this batch. Use only after publication succeeds.
    #[must_use]
    pub fn linked_backlog(&self) -> u64 {
        if !self.base.record().root().linked_refs() {
            return 0;
        }
        self.refs
            .iter()
            .map(|entry| {
                entry
                    .candidate
                    .visible(&Default::default())
                    .linked_leaf_hint()
            })
            .max()
            .unwrap_or_default()
    }

    /// Canonical plan and ref edits bound to the immutable publication descriptor.
    #[must_use]
    pub fn transaction(&self) -> &CapsuleTransaction {
        &self.transaction
    }

    /// Identify the existing branch bound to this planned group member.
    pub fn group_branch(&self) -> Result<&str> {
        let [edit] = self.transaction.edits() else {
            return Err(WriteError::Cancelled);
        };
        if self.transaction.plan_id().is_none()
            || edit.expected_old().is_none()
            || edit.new_oid().is_none()
            || !edit.ref_name().starts_with("refs/heads/")
        {
            return Err(WriteError::Cancelled);
        }
        Ok(edit.ref_name())
    }

    /// Return the physical frontier bytes retained by one prepared ref successor.
    pub fn ref_frontier_bytes(&self, ref_name: &str) -> Result<u64> {
        let state = self
            .refs
            .iter()
            .find(|prepared| prepared.candidate.ref_name() == ref_name)
            .ok_or_else(|| {
                WriteError::Internal("prepared publication does not contain the ref".to_owned())
            })?
            .candidate
            .visible(&std::collections::BTreeSet::new());
        if state.is_linked() {
            return Err(WriteError::Internal(
                "linked ref byte accounting requires a captured view".into(),
            ));
        }
        state.frontier().iter().try_fold(0u64, |total, pointer| {
            total.checked_add(pointer.size()).ok_or_else(|| {
                WriteError::Internal("prepared ref frontier byte count overflowed".to_owned())
            })
        })
    }

    /// Bind storage admission to the verified leaf and its prepared ref successors.
    pub fn candidate(&self) -> Result<PublicationCandidate> {
        let [leaf] = self.run.capsules() else {
            return Err(WriteError::Internal(
                "publication requires one leaf capsule".to_owned(),
            ));
        };
        Ok(PublicationCandidate {
            descriptor: self.coordinated_publication()?,
            runs: successor_runs(&self.refs),
            catalog: leaf.pointer_catalog_delta()?,
        })
    }

    /// Return the exact coordinator payload that authorizes this publication.
    pub fn coordinated_publication(
        &self,
    ) -> Result<crab_coordination::write_coordinator::CoordinatedCapsulePublication> {
        let transaction_id = self.transaction.id()?;
        if self.base.record().root().linked_refs() {
            return Err(WriteError::Internal(
                "coordinated publication requires format 2".into(),
            ));
        }
        Ok(coordinated_publication_descriptor(
            self.base.record().digest(),
            &transaction_id,
            self.run.hash(),
            self.run.bytes().len() as u64,
        ))
    }
}

/// Build the deterministic coordinator descriptor for one verified leaf run.
#[must_use]
pub fn coordinated_publication_descriptor(
    base_root_digest: &str,
    transaction_id: &str,
    run_hash: &str,
    run_size: u64,
) -> crab_coordination::write_coordinator::CoordinatedCapsulePublication {
    crab_coordination::write_coordinator::CoordinatedCapsulePublication {
        base_root_digest: base_root_digest.to_owned(),
        transaction_id: transaction_id.to_owned(),
        activation_id: coordinated_activation_id(transaction_id, run_hash),
        run_hash: run_hash.to_owned(),
        run_size,
    }
}

/// Consume a verified capsule, upload its run, and capture exact CAS bases for its refs.
pub async fn prepare_publication(
    router: &StoreLayout<Store>,
    base: RootSnapshot,
    transaction: &CapsuleTransaction,
    capsule: Capsule,
) -> Result<PreparedCapsulePublication> {
    let push_ref_head_bases = std::collections::BTreeMap::new();
    prepare_publication_with_ref_head_bases(
        router,
        base,
        transaction,
        capsule,
        &push_ref_head_bases,
    )
    .await
}

async fn prepare_leaf(
    router: &StoreLayout<Store>,
    base: &RootSnapshot,
    transaction: &CapsuleTransaction,
    capsule: Capsule,
    push_ref_head_bases: &std::collections::BTreeMap<String, Option<(Bytes, ETag)>>,
    maintenance: Maintenance<'_>,
) -> Result<(Vec<RefHeadSnapshot>, CapsuleRun)> {
    validate_capsule_binding(base, transaction, &capsule)?;
    let root = base.record().root();
    let snapshots = futures_util::stream::iter(transaction.edits().iter().cloned().map(|edit| {
        let captured = push_ref_head_bases.get(edit.ref_name()).cloned();
        // A head may rebase across linked history and load a whole run. Keep
        // that future off the buffered publisher's stack even for inline refs.
        Box::pin(async move {
            let captured = match captured {
                Some(captured) => captured,
                None => fetch_ref_head(router, edit.ref_name()).await?,
            };
            read_ref_head_from_capture(router, root, edit.ref_name(), captured, maintenance).await
        })
    }))
    .buffered(REF_PREPARATION_CONCURRENCY)
    .try_collect::<Vec<_>>()
    .await?;
    for (edit, snapshot) in transaction.edits().iter().zip(&snapshots) {
        if snapshot.visible.oid() != edit.expected_old() {
            return Err(WriteError::RefChanged {
                ref_name: edit.ref_name().to_owned(),
                path: router
                    .capsule_ref_head_path(&crab_metadata::capsule_protocol::capsule_ref_name_key(
                        edit.ref_name(),
                    ))
                    .to_string(),
            });
        }
    }

    // Leaf authentication scans the full payload. Keep lease renewal and
    // other async work schedulable while encoding a large publication.
    let mut history = RefHistory::default();
    for snapshot in &snapshots {
        history.include(snapshot.head.ref_name(), &snapshot.visible);
    }
    let run = tokio::task::spawn_blocking(move || leaf_with_history(capsule, history)).await??;
    Ok((snapshots, run))
}

/// Prepare publication using ref-head versions already captured by push admission.
pub async fn prepare_publication_with_ref_head_bases(
    router: &StoreLayout<Store>,
    base: RootSnapshot,
    transaction: &CapsuleTransaction,
    capsule: Capsule,
    push_ref_head_bases: &std::collections::BTreeMap<String, Option<(Bytes, ETag)>>,
) -> Result<PreparedCapsulePublication> {
    prepare_with_maintenance(
        router,
        base,
        transaction,
        capsule,
        push_ref_head_bases,
        Maintenance::Inline,
    )
    .await
}

#[derive(Clone, Copy)]
enum Maintenance<'a> {
    Inline,
    Background(&'a CommittedActivations),
}

/// Prepare one managed branch move whose owner schedules background checkpoints.
/// Always persist the leaf for decision recovery, even when a full frontier rolls up.
pub async fn prepare_group_member(
    router: &StoreLayout<Store>,
    recent: &CommittedActivations,
    base: RootSnapshot,
    transaction: &CapsuleTransaction,
    capsule: Capsule,
) -> Result<PreparedCapsulePublication> {
    let prepared = prepare_with_maintenance(
        router,
        base,
        transaction,
        capsule,
        &Default::default(),
        Maintenance::Background(recent),
    )
    .await?;
    prepared.group_branch()?;
    Ok(prepared)
}

async fn prepare_with_maintenance(
    router: &StoreLayout<Store>,
    base: RootSnapshot,
    transaction: &CapsuleTransaction,
    capsule: Capsule,
    push_ref_head_bases: &std::collections::BTreeMap<String, Option<(Bytes, ETag)>>,
    maintenance: Maintenance<'_>,
) -> Result<PreparedCapsulePublication> {
    let transaction_id = transaction.id()?;
    let (snapshots, run) = prepare_leaf(
        router,
        &base,
        transaction,
        capsule,
        push_ref_head_bases,
        maintenance,
    )
    .await?;
    let leaf = &run;
    let pointer = &run_pointer(&run)?;
    let generation = base.record().root().generation();
    let transaction_key = transaction_id.as_str();
    let prepared =
        futures_util::stream::iter(transaction.edits().iter().cloned().zip(snapshots).map(
            move |(edit, snapshot)| async move {
                // Managed repositories checkpoint in the background. If that
                // worker falls behind, keep the hard frontier bound and source
                // retention rules of the ordinary publication path.
                if matches!(maintenance, Maintenance::Background(_))
                    && snapshot.visible.frontier().len()
                        < crab_metadata::capsule_protocol::MAX_CAPSULE_REF_FRONTIER
                {
                    let mut frontier = snapshot.visible.frontier().to_vec();
                    frontier.push(pointer.clone());
                    return Ok((successor(snapshot, &edit, transaction_key, frontier)?, None));
                }
                prepare_ref_successor(
                    router,
                    snapshot,
                    &edit,
                    transaction_key,
                    pointer,
                    Some(leaf),
                    generation,
                )
                .await
            },
        ))
        .buffered(REF_PREPARATION_CONCURRENCY)
        .try_collect::<Vec<_>>()
        .await?;
    let mut immutable_runs = vec![run.clone()];
    immutable_runs.extend(
        prepared
            .iter()
            .filter_map(|(_, compacted)| compacted.clone()),
    );
    let started = Instant::now();
    let uploaded = if matches!(maintenance, Maintenance::Background(_)) && immutable_runs.len() == 1
    {
        // A single managed leaf can use the same provider receipt as a
        // direct push. Compaction still drains all distinct runs together.
        let path = router.capsule_path(run.hash());
        router
            .store()
            .put_direct_capsule(&path, run.bytes().clone())
            .await
            .map(|_| ())
            .map_err(WriteError::from)
    } else {
        upload_immutable_runs(router, immutable_runs).await
    };
    tracing::info!(
        phase = "upload",
        %transaction_id,
        succeeded = uploaded.is_ok(),
        elapsed_ms = started.elapsed().as_secs_f64() * 1000.0,
        "Git capsule publication phase finished"
    );
    uploaded?;
    let refs = prepared
        .into_iter()
        .map(|(prepared, _)| prepared)
        .collect::<Vec<_>>();

    Ok(PreparedCapsulePublication {
        base,
        transaction: transaction.clone(),
        run,
        refs,
    })
}

/// Make a prepared capsule visible and resolve any uncertain commit outcome.
///
/// Callers retain ref/GC leases and check cancellation before entering. Await
/// completion without dropping this future, including after lease renewal loss.
pub async fn publish_prepared(
    router: &StoreLayout<Store>,
    prepared: PreparedCapsulePublication,
) -> Result<RootSnapshot> {
    publish_prepared_checked(router, prepared, None).await
}

/// A caller's final authority check before a capsule becomes visible.
pub type VisibilityCheck<'a> =
    dyn Fn() -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>> + Sync + 'a;

/// Immutable objects prepared for a decision, including ref compaction output.
pub struct PublicationCandidate {
    pub descriptor: crab_coordination::write_coordinator::CoordinatedCapsulePublication,
    pub runs: std::collections::BTreeMap<String, u64>,
    /// In-memory leaf delta. Streamed publishers own their external dependencies.
    pub catalog: Option<crab_metadata::capsule_protocol::PointerCatalog>,
}

fn successor_runs(refs: &[PreparedRefHead]) -> std::collections::BTreeMap<String, u64> {
    let active = std::collections::BTreeSet::new();
    refs.iter()
        .flat_map(|head| head.candidate.visible(&active).frontier())
        .map(|run| (run.hash().to_owned(), run.size()))
        .collect()
}

/// Record the immutable capsule decision before any visible provider write.
pub type PublicationDecision<'a> = dyn Fn(PublicationCandidate) -> Pin<Box<dyn Future<Output = Result<bool>> + Send + 'a>>
    + Send
    + Sync
    + 'a;

/// Record exact ref successors after their CASes and before they become visible.
pub type ActivationObserver<'a> = dyn for<'b> Fn(ActivationFrontier<'b>) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'b>>
    + Send
    + Sync
    + 'a;

/// Prepared input for the ref activation's visibility operation.
pub struct ActivationFrontier<'a> {
    pub activation: &'a str,
    pub transaction: &'a str,
    pub base: &'a RootRecord,
    written: &'a [ref_commit::WrittenHead],
}

impl ActivationFrontier<'_> {
    /// Return the exact installed heads, each carrying both visible and prepared state.
    pub fn heads(&self) -> impl ExactSizeIterator<Item = &CapsuleRefHead> {
        self.written.iter().map(|(_, successor, _)| successor)
    }
}

/// Authority and optional pre-visibility evidence sink for a coordinated write.
pub struct PublicationAuthority<'a> {
    pub decide: Box<PublicationDecision<'a>>,
    pub observe_activation: Option<Box<ActivationObserver<'static>>>,
}

/// Publish ref heads only after an external authority durably decides the capsule.
pub async fn publish_prepared_authorized(
    router: &StoreLayout<Store>,
    prepared: PreparedCapsulePublication,
    authority: Option<PublicationAuthority<'_>>,
) -> Result<RootSnapshot> {
    let Some(authority) = authority else {
        return publish_prepared(router, prepared).await;
    };
    if !(authority.decide)(prepared.candidate()?).await? {
        return Err(WriteError::Cancelled);
    }
    // The intent and materialization can both be recovered after the decision.
    async {
        let publication = coordinate_prepared_publication(router, prepared).await?;
        materialize_coordinated(router, publication, authority.observe_activation.as_deref()).await
    }
    .await
    .map_err(|error| WriteError::PublicationAuthority(Box::new(error)))
}

/// Publish a prepared capsule after checking caller authority at visibility.
///
/// A failed check aborts any invisible prepared heads. Storage outcome
/// recovery still applies once the conditional visibility write is attempted.
pub async fn publish_prepared_checked(
    router: &StoreLayout<Store>,
    prepared: PreparedCapsulePublication,
    check: Option<&VisibilityCheck<'_>>,
) -> Result<RootSnapshot> {
    let PreparedCapsulePublication {
        base,
        transaction,
        refs,
        ..
    } = prepared;
    publish_refs(router, base, &transaction, refs, check).await
}

fn streamed_transaction_id(
    base: &RootSnapshot,
    transaction: &CapsuleTransaction,
    run: &crab_metadata::capsule_protocol::StreamedLeafRun,
) -> Result<String> {
    base.record().root().require_current_format()?;
    if let Some(fence) = base.record().root().gc_fence() {
        return Err(WriteError::CapsuleGcFenced {
            fence_id: fence.id().to_owned(),
            expires_at_unix: fence.expires_at_unix(),
        });
    }
    let transaction_id = transaction.id()?;
    if transaction.base_root_digest() != base.record().digest()
        || run.newest_base_root_digest() != base.record().digest()
        || run.transaction_ids() != [transaction_id.clone()]
    {
        return Err(WriteError::CorruptObject {
            path: "capsule-protocol streamed run".to_owned(),
            reason:
                "streamed run, transaction, and advertised root are not cryptographically bound"
                    .to_owned(),
        });
    }
    Ok(transaction_id)
}

async fn upload_streamed_run(
    router: &StoreLayout<Store>,
    transaction_id: &str,
    run: &crab_metadata::capsule_protocol::StreamedLeafRun,
    body: std::sync::Arc<dyn crab_storage::MultipartUploadSource>,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<CapsulePointer> {
    let started = Instant::now();
    let path = router.capsule_path(run.hash());
    // A retried publication finds its own content-addressed run already stored.
    let stored = match router.store().head(&path).await {
        Ok(meta) => meta.size == run.size(),
        Err(StorageError::NotFound { .. }) => false,
        Err(error) => return Err(error.into()),
    };
    if !stored {
        let hash: [u8; 32] = blake3::Hash::from_hex(run.hash())
            .map_err(|_| WriteError::Internal("streamed run hash is not BLAKE3 hex".to_owned()))?
            .into();
        router
            .store()
            .put_multipart_source_retry(
                &path,
                body,
                run.size(),
                hash,
                STREAMED_RUN_PART_BYTES,
                cancel,
                None,
            )
            .await?;
    }
    tracing::info!(
        phase = "streamed_upload",
        %transaction_id,
        bytes = run.size(),
        reused = stored,
        elapsed_ms = started.elapsed().as_secs_f64() * 1000.0,
        "Git capsule publication phase finished"
    );
    Ok(CapsulePointer::new(
        run.hash(),
        run.size(),
        run.control_offset(),
        run.control_size(),
        run.footer_hash(),
        run.level(),
        run.transaction_ids(),
        run.newest_base_root_digest(),
    )?)
}

/// Install the first complete ref map and its verified run in one root CAS.
///
/// Only for an unpublished, exclusively leased import whose entire ref namespace
/// is empty. Ordinary writers must use independent ref heads after cutover.
pub async fn publish_initial_streamed(
    router: &StoreLayout<Store>,
    base: RootSnapshot,
    transaction: &CapsuleTransaction,
    run: &crab_metadata::capsule_protocol::StreamedLeafRun,
    body: std::sync::Arc<dyn crab_storage::MultipartUploadSource>,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<RootSnapshot> {
    let transaction_id = streamed_transaction_id(&base, transaction, run)?;
    let root = base.record().root();
    let path = router.capsule_root_path();
    if !root.is_pristine_origin() || transaction.plan_id().is_some() {
        return Err(WriteError::CapsuleRootChanged {
            path: path.to_string(),
        });
    }
    let mut refs = std::collections::BTreeMap::new();
    let mut peeled = std::collections::BTreeMap::new();
    for edit in transaction.edits() {
        let (None, Some(oid)) = (edit.expected_old(), edit.new_oid()) else {
            return Err(WriteError::RefChanged {
                ref_name: edit.ref_name().to_owned(),
                path: path.to_string(),
            });
        };
        refs.insert(edit.ref_name().to_owned(), oid.to_owned());
        if let Some(target) = edit.peeled_oid() {
            peeled.insert(edit.ref_name().to_owned(), target.to_owned());
        }
    }
    if !refs.contains_key(root.head()) {
        return Err(WriteError::CapsuleRootChanged {
            path: path.to_string(),
        });
    }
    let pointer = upload_streamed_run(router, &transaction_id, run, body, cancel).await?;
    let next = root.advance(
        base.record().digest(),
        refs,
        peeled,
        vec![pointer],
        &transaction_id,
    )?;
    let candidate = RootRecord::encode(next)?;
    if cancel.is_cancelled() {
        return Err(WriteError::Cancelled);
    }
    // A retry after a lost response can report a conflict even though this
    // exact run committed. Only the authenticated candidate proves success.
    match router
        .store()
        .update(&path, candidate.bytes().clone(), base.etag().clone())
        .await
    {
        Ok(etag) => Ok(base.committed_successor(candidate, etag)?),
        Err(source) => match open_root(router).await {
            Ok(actual) if actual.record().digest() == candidate.digest() => Ok(actual),
            Ok(_) if matches!(source, StorageError::StateConflict { .. }) => {
                Err(WriteError::CapsuleRootChanged {
                    path: path.to_string(),
                })
            }
            other => Err(WriteError::CapsuleCommitUncertain {
                transaction_id,
                source: Box::new(source),
                verification: other.err().map(Box::new),
            }),
        },
    }
}

/// Upload a streamed leaf run, then publish it through the same ref heads.
///
/// `body` must yield the run's exact wire bytes; the upload verifies them
/// against the run's BLAKE3 identity before completing. The run is stored
/// before any ref head is prepared, so frontier compaction reads it like any
/// other source. Callers hold ref leases and GC fences exactly as for
/// [`publish`], and check cancellation before calling.
pub async fn publish_streamed(
    router: &StoreLayout<Store>,
    base: RootSnapshot,
    transaction: &CapsuleTransaction,
    run: &crab_metadata::capsule_protocol::StreamedLeafRun,
    body: std::sync::Arc<dyn crab_storage::MultipartUploadSource>,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<RootSnapshot> {
    publish_streamed_authorized(router, base, transaction, run, body, cancel, None).await
}

/// Stream and verify the immutable run before asking its visibility authority to commit.
pub async fn publish_streamed_authorized(
    router: &StoreLayout<Store>,
    base: RootSnapshot,
    transaction: &CapsuleTransaction,
    run: &crab_metadata::capsule_protocol::StreamedLeafRun,
    body: std::sync::Arc<dyn crab_storage::MultipartUploadSource>,
    cancel: &tokio_util::sync::CancellationToken,
    authority: Option<PublicationAuthority<'_>>,
) -> Result<RootSnapshot> {
    // A pre-encoded server import cannot bind the predecessor pages captured here.
    if base.record().root().linked_refs() {
        return Err(WriteError::Internal(
            "streamed import requires format 2".into(),
        ));
    }
    let transaction_id = streamed_transaction_id(&base, transaction, run)?;
    let root = base.record().root();
    let snapshots = futures_util::stream::iter(
        transaction
            .edits()
            .iter()
            .cloned()
            .map(|edit| async move { read_ref_head(router, root, edit.ref_name()).await }),
    )
    .buffered(REF_PREPARATION_CONCURRENCY)
    .try_collect::<Vec<_>>()
    .await?;
    for (edit, snapshot) in transaction.edits().iter().zip(&snapshots) {
        if snapshot.visible.oid() != edit.expected_old() {
            return Err(WriteError::RefChanged {
                ref_name: edit.ref_name().to_owned(),
                path: router
                    .capsule_ref_head_path(&crab_metadata::capsule_protocol::capsule_ref_name_key(
                        edit.ref_name(),
                    ))
                    .to_string(),
            });
        }
    }
    let pointer = &upload_streamed_run(router, &transaction_id, run, body, cancel).await?;
    let generation = root.generation();
    let transaction_key = transaction_id.as_str();
    let prepared =
        futures_util::stream::iter(transaction.edits().iter().cloned().zip(snapshots).map(
            move |(edit, snapshot)| async move {
                prepare_ref_successor(
                    router,
                    snapshot,
                    &edit,
                    transaction_key,
                    pointer,
                    None,
                    generation,
                )
                .await
            },
        ))
        .buffered(REF_PREPARATION_CONCURRENCY)
        .try_collect::<Vec<_>>()
        .await?;
    let compacted = prepared
        .iter()
        .filter_map(|(_, compacted)| compacted.clone())
        .collect::<Vec<_>>();
    upload_immutable_runs(router, compacted).await?;
    if cancel.is_cancelled() {
        return Err(WriteError::Cancelled);
    }
    let refs = prepared.into_iter().map(|(prepared, _)| prepared).collect();
    let Some(authority) = authority else {
        return publish_refs(router, base, transaction, refs, None).await;
    };
    let descriptor = coordinated_publication_descriptor(
        base.record().digest(),
        &transaction_id,
        run.hash(),
        run.size(),
    );
    let candidate = PublicationCandidate {
        descriptor: descriptor.clone(),
        runs: successor_runs(&refs),
        catalog: None,
    };
    if !(authority.decide)(candidate).await? {
        return Err(WriteError::Cancelled);
    }
    async {
        let intent = coordinated_plan(router, transaction, &descriptor).await?;
        materialize_authorized_refs(
            router,
            base,
            transaction,
            refs,
            &descriptor,
            intent,
            authority.observe_activation.as_deref(),
        )
        .await
    }
    .await
    .map_err(|error| WriteError::PublicationAuthority(Box::new(error)))
}

async fn publish_refs(
    router: &StoreLayout<Store>,
    base: RootSnapshot,
    transaction: &CapsuleTransaction,
    refs: Vec<PreparedRefHead>,
    check: Option<&VisibilityCheck<'_>>,
) -> Result<RootSnapshot> {
    let transaction_id = transaction.id()?;

    if refs.len() == 1 && transaction.plan_id().is_none() {
        let prepared = refs
            .into_iter()
            .next()
            .ok_or_else(|| WriteError::Internal("single-ref publication disappeared".to_owned()))?;
        if let Some(check) = check {
            check().await?;
        }
        let started = Instant::now();
        let committed = commit_single_ref(router, prepared).await;
        tracing::info!(
            phase = "ref_cas",
            %transaction_id,
            succeeded = committed.is_ok(),
            elapsed_ms = started.elapsed().as_secs_f64() * 1000.0,
            "Git capsule publication phase finished"
        );
        committed?;
        return verify_ref_epoch(router, &base).await;
    }

    let activation_id = activation_id(&transaction_id);
    let plan_intent = match transaction.plan_id() {
        Some(_) => Some(
            crab_metadata::capsule_protocol::prepare_capsule_plan(
                router.store(),
                router,
                transaction,
                &activation_id,
            )
            .await?,
        ),
        None => None,
    };
    let started = Instant::now();
    let committed =
        commit_multi_ref(router, &transaction_id, &activation_id, refs, check, None).await;
    tracing::info!(
        phase = "ref_transaction",
        %transaction_id,
        succeeded = committed.is_ok(),
        elapsed_ms = started.elapsed().as_secs_f64() * 1000.0,
        "Git capsule publication phase finished"
    );
    committed?;
    if let Some(intent) = plan_intent {
        crab_metadata::capsule_protocol::publish_capsule_plan_receipt(
            router.store(),
            router,
            &intent,
        )
        .await?;
    }
    verify_ref_epoch(router, &base).await
}

/// Prepared v2 publication whose immutable bytes and optional plan intent are durable.
#[derive(Debug)]
pub struct CoordinatedPreparedCapsulePublication {
    prepared: PreparedCapsulePublication,
    descriptor: crab_coordination::write_coordinator::CoordinatedCapsulePublication,
    plan_intent: Option<crab_metadata::capsule_protocol::CapsulePlanReceipt>,
}

/// Regional visibility proof produced while replaying a coordinator decision.
#[derive(Debug)]
pub struct CoordinatedRepairOutcome {
    root: RootSnapshot,
    activation_id: String,
}

impl CoordinatedRepairOutcome {
    /// Return the root snapshot against which the repaired transaction was applied.
    #[must_use]
    pub fn root(&self) -> &RootSnapshot {
        &self.root
    }

    /// Return the committed regional activation that made the transaction visible.
    #[must_use]
    pub fn activation_id(&self) -> &str {
        &self.activation_id
    }
}

impl CoordinatedPreparedCapsulePublication {
    /// Return the exact immutable publication that the coordinator must commit.
    #[must_use]
    pub fn descriptor(
        &self,
    ) -> &crab_coordination::write_coordinator::CoordinatedCapsulePublication {
        &self.descriptor
    }
}

/// Prepare immutable bytes before an external coordinator commits the ref edits.
pub async fn prepare_coordinated_publication(
    router: &StoreLayout<Store>,
    base: RootSnapshot,
    transaction: &CapsuleTransaction,
    capsule: Capsule,
) -> Result<CoordinatedPreparedCapsulePublication> {
    let push_ref_head_bases = std::collections::BTreeMap::new();
    prepare_coordinated_publication_with_ref_head_bases(
        router,
        base,
        transaction,
        capsule,
        &push_ref_head_bases,
    )
    .await
}

/// Prepare coordinated publication from ref-head versions captured by push admission.
pub async fn prepare_coordinated_publication_with_ref_head_bases(
    router: &StoreLayout<Store>,
    base: RootSnapshot,
    transaction: &CapsuleTransaction,
    capsule: Capsule,
    push_ref_head_bases: &std::collections::BTreeMap<String, Option<(Bytes, ETag)>>,
) -> Result<CoordinatedPreparedCapsulePublication> {
    let prepared = prepare_publication_with_ref_head_bases(
        router,
        base,
        transaction,
        capsule,
        push_ref_head_bases,
    )
    .await?;
    coordinate_prepared_publication(router, prepared).await
}

/// Persist the plan intent for a prepared publication using its coordinated activation.
pub async fn coordinate_prepared_publication(
    router: &StoreLayout<Store>,
    prepared: PreparedCapsulePublication,
) -> Result<CoordinatedPreparedCapsulePublication> {
    let descriptor = prepared.coordinated_publication()?;
    let plan_intent = coordinated_plan(router, &prepared.transaction, &descriptor).await?;
    Ok(CoordinatedPreparedCapsulePublication {
        prepared,
        descriptor,
        plan_intent,
    })
}

async fn coordinated_plan(
    router: &StoreLayout<Store>,
    transaction: &CapsuleTransaction,
    descriptor: &crab_coordination::write_coordinator::CoordinatedCapsulePublication,
) -> Result<Option<crab_metadata::capsule_protocol::CapsulePlanReceipt>> {
    Ok(match transaction.plan_id() {
        Some(_) => Some(
            crab_metadata::capsule_protocol::prepare_capsule_plan(
                router.store(),
                router,
                transaction,
                &descriptor.activation_id,
            )
            .await?,
        ),
        None => None,
    })
}

/// Materialize one already-committed coordinator decision in a writer region.
pub async fn materialize_coordinated_publication(
    router: &StoreLayout<Store>,
    publication: CoordinatedPreparedCapsulePublication,
) -> Result<RootSnapshot> {
    materialize_coordinated(router, publication, None).await
}

async fn materialize_coordinated(
    router: &StoreLayout<Store>,
    publication: CoordinatedPreparedCapsulePublication,
    observer: Option<&ActivationObserver<'_>>,
) -> Result<RootSnapshot> {
    let CoordinatedPreparedCapsulePublication {
        prepared,
        descriptor,
        plan_intent,
    } = publication;
    let PreparedCapsulePublication {
        base,
        transaction,
        refs,
        ..
    } = prepared;
    materialize_authorized_refs(
        router,
        base,
        &transaction,
        refs,
        &descriptor,
        plan_intent,
        observer,
    )
    .await
}

async fn materialize_authorized_refs(
    router: &StoreLayout<Store>,
    base: RootSnapshot,
    transaction: &CapsuleTransaction,
    refs: Vec<PreparedRefHead>,
    descriptor: &crab_coordination::write_coordinator::CoordinatedCapsulePublication,
    plan_intent: Option<crab_metadata::capsule_protocol::CapsulePlanReceipt>,
    observer: Option<&ActivationObserver<'_>>,
) -> Result<RootSnapshot> {
    let transaction_id = transaction.id()?;
    if transaction_id != descriptor.transaction_id
        || base.record().digest() != descriptor.base_root_digest
    {
        return Err(WriteError::CorruptObject {
            path: "capsule-protocol coordinated publication".to_owned(),
            reason: "prepared publication no longer matches its coordinator descriptor".to_owned(),
        });
    }
    commit_multi_ref(
        router,
        &descriptor.transaction_id,
        &descriptor.activation_id,
        refs,
        None,
        observer.map(|save| (base.record(), save)),
    )
    .await?;
    if let Some(intent) = plan_intent {
        crab_metadata::capsule_protocol::publish_capsule_plan_receipt(
            router.store(),
            router,
            &intent,
        )
        .await?;
    }
    verify_ref_epoch(router, &base).await
}

/// Replay one coordinator-authorized v2 publication from immutable regional bytes.
pub async fn materialize_coordinated_repair(
    router: &StoreLayout<Store>,
    base: RootSnapshot,
    descriptor: &crab_coordination::write_coordinator::CoordinatedCapsulePublication,
    observer: Option<&ActivationObserver<'_>>,
) -> Result<CoordinatedRepairOutcome> {
    base.record().root().require_current_format()?;
    if base.record().root().linked_refs() {
        return Err(WriteError::Internal(
            "coordinated repair requires format 2".into(),
        ));
    }
    let (run, _, transaction) = load_coordinated_publication(router, descriptor).await?;
    let refs = match prepare_repair(router, &base, descriptor, &run, &transaction).await? {
        Repair::Visible(activation_id) => {
            let root = verify_ref_epoch(router, &base).await?;
            return Ok(CoordinatedRepairOutcome {
                root,
                activation_id,
            });
        }
        Repair::Pending(refs) => refs,
    };
    let activation_id = activation_id(&descriptor.transaction_id);
    commit_multi_ref(
        router,
        &descriptor.transaction_id,
        &activation_id,
        refs,
        None,
        observer.map(|save| (base.record(), save)),
    )
    .await?;
    let root = verify_ref_epoch(router, &base).await?;
    Ok(CoordinatedRepairOutcome {
        root,
        activation_id,
    })
}

enum Repair {
    Visible(String),
    Pending(Vec<PreparedRefHead>),
}

async fn prepare_repair(
    router: &StoreLayout<Store>,
    base: &RootSnapshot,
    descriptor: &crab_coordination::write_coordinator::CoordinatedCapsulePublication,
    run: &CapsuleRun,
    transaction: &CapsuleTransaction,
) -> Result<Repair> {
    let root = base.record().root();
    let snapshots = futures_util::stream::iter(
        transaction
            .edits()
            .iter()
            .cloned()
            .map(move |edit| async move { read_ref_head(router, root, edit.ref_name()).await }),
    )
    .buffered(REF_PREPARATION_CONCURRENCY)
    .try_collect::<Vec<_>>()
    .await?;
    if snapshots.iter().all(|snapshot| {
        ref_state_contains_transaction(&snapshot.visible, &descriptor.transaction_id)
    }) {
        let activation_id = visible_transaction_activation(router, &snapshots, descriptor).await?;
        return Ok(Repair::Visible(activation_id));
    }
    for (edit, snapshot) in transaction.edits().iter().zip(&snapshots) {
        if snapshot.visible.oid() != edit.expected_old() {
            return Err(WriteError::RefChanged {
                ref_name: edit.ref_name().to_owned(),
                path: router
                    .capsule_ref_head_path(&crab_metadata::capsule_protocol::capsule_ref_name_key(
                        edit.ref_name(),
                    ))
                    .to_string(),
            });
        }
    }
    let leaf = run;
    let pointer = &run_pointer(run)?;
    let generation = base.record().root().generation();
    let transaction_key = descriptor.transaction_id.as_str();
    let prepared =
        futures_util::stream::iter(transaction.edits().iter().cloned().zip(snapshots).map(
            move |(edit, snapshot)| async move {
                prepare_ref_successor(
                    router,
                    snapshot,
                    &edit,
                    transaction_key,
                    pointer,
                    Some(leaf),
                    generation,
                )
                .await
            },
        ))
        .buffered(REF_PREPARATION_CONCURRENCY)
        .try_collect::<Vec<_>>()
        .await?;
    let compacted = prepared
        .iter()
        .filter_map(|(_, run)| run.clone())
        .collect::<Vec<_>>();
    upload_immutable_runs(router, compacted).await?;
    let refs = prepared.into_iter().map(|(prepared, _)| prepared).collect();
    Ok(Repair::Pending(refs))
}

async fn verify_ref_epoch(
    router: &StoreLayout<Store>,
    base: &RootSnapshot,
) -> Result<RootSnapshot> {
    let observed = open_root(router).await?;
    if observed.record().root().repository_id() != base.record().root().repository_id() {
        return Err(WriteError::CorruptObject {
            path: router.capsule_root_path().to_string(),
            reason: "repository identity changed during ref publication".to_owned(),
        });
    }
    if observed.record().root().ref_epoch() != base.record().root().ref_epoch() {
        return Err(WriteError::CapsuleRefEpochChanged {
            path: router.capsule_root_path().to_string(),
            expected_epoch: base.record().root().ref_epoch().to_owned(),
            actual_epoch: observed.record().root().ref_epoch().to_owned(),
        });
    }
    Ok(observed)
}

async fn visible_transaction_activation(
    router: &StoreLayout<Store>,
    snapshots: &[RefHeadSnapshot],
    descriptor: &crab_coordination::write_coordinator::CoordinatedCapsulePublication,
) -> Result<String> {
    let mut activations = snapshots
        .iter()
        .filter_map(|snapshot| snapshot.head.prepared_activation_id())
        .collect::<std::collections::BTreeSet<_>>();
    if activations.len() == 1 {
        let activation_id = activations
            .pop_first()
            .map(str::to_owned)
            .ok_or_else(|| WriteError::Internal("regional activation disappeared".to_owned()))?;
        if committed_activation_matches(router, &activation_id, &descriptor.transaction_id).await? {
            return Ok(activation_id);
        }
    }
    for metadata in router
        .store()
        .list_prefix(&router.capsule_committed_transactions_prefix())
        .await?
    {
        let (body, _) = router
            .store()
            .get_with_etag_bounded(
                &metadata.location,
                crab_metadata::capsule_protocol::MAX_CAPSULE_TRANSACTION_RECORD_BYTES,
            )
            .await?;
        let record = crab_metadata::capsule_protocol::CapsuleTransactionRecord::decode(&body)?;
        if router.capsule_committed_transaction_path(record.activation_id()) != metadata.location {
            return Err(WriteError::CorruptObject {
                path: metadata.location.to_string(),
                reason: "committed transaction marker key does not match its activation".to_owned(),
            });
        }
        if record.status() == crab_metadata::capsule_protocol::CapsuleTransactionStatus::Committed
            && record.contains_transaction(&descriptor.transaction_id)
        {
            return Ok(record.activation_id().to_owned());
        }
    }
    Err(WriteError::CorruptObject {
        path: "capsule-protocol coordinated repair".to_owned(),
        reason: format!(
            "visible transaction {} has no unique regional activation",
            descriptor.transaction_id
        ),
    })
}

async fn committed_activation_matches(
    router: &StoreLayout<Store>,
    activation_id: &str,
    transaction_id: &str,
) -> Result<bool> {
    let path = router.capsule_committed_transaction_path(activation_id);
    let (body, _) = match router
        .store()
        .get_with_etag_bounded(
            &path,
            crab_metadata::capsule_protocol::MAX_CAPSULE_TRANSACTION_RECORD_BYTES,
        )
        .await
    {
        Ok(record) => record,
        Err(StorageError::NotFound { .. }) => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    let record = crab_metadata::capsule_protocol::CapsuleTransactionRecord::decode(&body)?;
    Ok(record.activation_id() == activation_id
        && record.contains_transaction(transaction_id)
        && record.status() == crab_metadata::capsule_protocol::CapsuleTransactionStatus::Committed)
}

/// Load the authenticated pointer delta from one coordinator-bound capsule run.
pub async fn coordinated_pointer_catalog_delta(
    router: &StoreLayout<Store>,
    descriptor: &crab_coordination::write_coordinator::CoordinatedCapsulePublication,
) -> Result<Option<crab_metadata::capsule_protocol::PointerCatalog>> {
    let (_, capsule, _) = load_coordinated_publication(router, descriptor).await?;
    Ok(capsule.pointer_catalog_delta()?)
}

/// Load the exact ref transaction authenticated by a coordinator-bound run.
pub async fn coordinated_transaction(
    router: &StoreLayout<Store>,
    descriptor: &crab_coordination::write_coordinator::CoordinatedCapsulePublication,
) -> Result<CapsuleTransaction> {
    let (_, _, transaction) = load_coordinated_publication(router, descriptor).await?;
    Ok(transaction)
}

async fn load_coordinated_publication(
    router: &StoreLayout<Store>,
    descriptor: &crab_coordination::write_coordinator::CoordinatedCapsulePublication,
) -> Result<(CapsuleRun, Capsule, CapsuleTransaction)> {
    if descriptor.activation_id
        != coordinated_activation_id(&descriptor.transaction_id, &descriptor.run_hash)
    {
        return Err(WriteError::CorruptObject {
            path: "capsule-protocol coordinated publication".to_owned(),
            reason: "coordinator activation identity does not match its transaction and run"
                .to_owned(),
        });
    }
    let path = router.capsule_path(&descriptor.run_hash);
    let (bytes, _) = router
        .store()
        .get_with_etag_bounded(&path, descriptor.run_size)
        .await?;
    if bytes.len() as u64 != descriptor.run_size
        || blake3::hash(&bytes).to_hex().as_str() != descriptor.run_hash
    {
        return Err(WriteError::CorruptObject {
            path: path.to_string(),
            reason: "coordinator capsule run identity does not match regional bytes".to_owned(),
        });
    }
    let run = CapsuleRun::decode(bytes)?;
    let capsule = run
        .capsules()
        .first()
        .cloned()
        .ok_or_else(|| WriteError::CorruptObject {
            path: path.to_string(),
            reason: "coordinator capsule run contains no publication".to_owned(),
        })?;
    if run.capsules().len() != 1
        || run.level() != 0
        || capsule.transaction_id() != descriptor.transaction_id
        || capsule.base_root_digest() != descriptor.base_root_digest
    {
        return Err(WriteError::CorruptObject {
            path: path.to_string(),
            reason: "coordinator descriptor does not bind this leaf capsule run".to_owned(),
        });
    }
    let transaction = capsule.transaction()?;
    if transaction.id()? != descriptor.transaction_id
        || transaction.base_root_digest() != descriptor.base_root_digest
    {
        return Err(WriteError::CorruptObject {
            path: path.to_string(),
            reason: "coordinator descriptor does not bind the capsule transaction".to_owned(),
        });
    }
    Ok((run, capsule, transaction))
}

fn ref_state_contains_transaction(
    state: &crab_metadata::capsule_protocol::CapsuleRefState,
    transaction_id: &str,
) -> bool {
    state.transaction_id() == Some(transaction_id)
        || state.checkpoint_transaction_id() == Some(transaction_id)
        || state.frontier().iter().any(|pointer| {
            pointer
                .transaction_ids()
                .iter()
                .any(|candidate| candidate == transaction_id)
        })
}

/// Recheck the complete Git ref namespace inside the caller's conflict-domain lease.
pub async fn validate_ref_namespace(
    router: &StoreLayout<Store>,
    root: &RepositoryRoot,
    edits: &[crab_metadata::capsule_protocol::CapsuleRefEdit],
) -> Result<()> {
    let edited_names = edits
        .iter()
        .map(|edit| edit.ref_name())
        .collect::<std::collections::BTreeSet<_>>();
    let prefix = router.capsule_ref_heads_prefix();
    let objects = router
        .store()
        .list_prefix_bounded(
            &prefix,
            crab_metadata::capsule_protocol::MAX_CAPSULE_REF_HEADS,
        )
        .await?
        .ok_or_else(|| WriteError::Internal("capsule ref-head limit exceeded".to_owned()))?;
    let prefix = format!("{prefix}/");
    let mut names = Vec::new();
    for object in objects {
        let key = object
            .location
            .as_ref()
            .strip_prefix(&prefix)
            .and_then(|name| name.strip_suffix(".json"))
            .ok_or_else(|| WriteError::CorruptObject {
                path: object.location.to_string(),
                reason: "capsule ref-head key has an invalid shape".to_owned(),
            })?;
        let name = crab_metadata::capsule_protocol::capsule_ref_name_from_key(key)?;
        if edited_names.iter().any(|edited| {
            name.as_str() == *edited
                || name
                    .strip_prefix(*edited)
                    .is_some_and(|suffix| suffix.starts_with('/'))
                || edited
                    .strip_prefix(&name)
                    .is_some_and(|suffix| suffix.starts_with('/'))
        }) {
            names.push(name);
        }
    }
    let heads = futures_util::stream::iter(
        names
            .into_iter()
            .map(move |name| async move { read_ref_head(router, root, &name).await }),
    )
    .buffered(REF_PREPARATION_CONCURRENCY)
    .try_collect::<Vec<_>>()
    .await?;
    let mut refs = root.refs().clone();
    for head in heads {
        match head.visible.oid() {
            Some(oid) => {
                refs.insert(head.head.ref_name().to_owned(), oid.to_owned());
            }
            None => {
                refs.remove(head.head.ref_name());
            }
        }
    }
    for edit in edits {
        match edit.new_oid() {
            Some(oid) => {
                refs.insert(edit.ref_name().to_owned(), oid.to_owned());
            }
            None => {
                refs.remove(edit.ref_name());
            }
        }
    }
    crab_git::refname::validate_ref_namespace(refs.keys().map(String::as_str))?;
    Ok(())
}

#[derive(Debug, Clone)]
struct RefHeadSnapshot {
    head: crab_metadata::capsule_protocol::CapsuleRefHead,
    visible: crab_metadata::capsule_protocol::CapsuleRefState,
    etag: Option<ETag>,
}

#[derive(Debug)]
struct PreparedRefHead {
    original: RefHeadSnapshot,
    candidate: crab_metadata::capsule_protocol::CapsuleRefHead,
}

async fn read_ref_head(
    router: &StoreLayout<Store>,
    root: &RepositoryRoot,
    ref_name: &str,
) -> Result<RefHeadSnapshot> {
    let captured = fetch_ref_head(router, ref_name).await?;
    read_ref_head_from_capture(router, root, ref_name, captured, Maintenance::Inline).await
}

async fn fetch_ref_head(
    router: &StoreLayout<Store>,
    ref_name: &str,
) -> Result<Option<(Bytes, ETag)>> {
    let path = router.capsule_ref_head_path(
        &crab_metadata::capsule_protocol::capsule_ref_name_key(ref_name),
    );
    match router.store().get_with_etag(&path).await {
        Ok(value) => Ok(Some(value)),
        Err(StorageError::NotFound { .. }) => Ok(None),
        Err(source) => Err(source.into()),
    }
}

async fn read_ref_head_from_capture(
    router: &StoreLayout<Store>,
    root: &RepositoryRoot,
    ref_name: &str,
    captured: Option<(Bytes, ETag)>,
    maintenance: Maintenance<'_>,
) -> Result<RefHeadSnapshot> {
    let path = router.capsule_ref_head_path(
        &crab_metadata::capsule_protocol::capsule_ref_name_key(ref_name),
    );
    let (head, etag) = match captured {
        Some((body, etag)) => {
            let head = crab_metadata::capsule_protocol::CapsuleRefHead::decode(&body)?;
            if head.ref_name() != ref_name {
                return Err(WriteError::CorruptObject {
                    path: path.to_string(),
                    reason: "capsule ref-head key does not match its ref name".to_owned(),
                });
            }
            if head.ref_epoch() == root.ref_epoch() {
                (head, Some(etag))
            } else {
                (
                    crab_metadata::capsule_protocol::CapsuleRefHead::from_root(
                        ref_name,
                        root.ref_epoch().to_owned(),
                        root.refs().get(ref_name).cloned(),
                        root.peeled_refs().get(ref_name).cloned(),
                    )?,
                    Some(etag),
                )
            }
        }
        None => (
            crab_metadata::capsule_protocol::CapsuleRefHead::from_root(
                ref_name,
                root.ref_epoch().to_owned(),
                root.refs().get(ref_name).cloned(),
                root.peeled_refs().get(ref_name).cloned(),
            )?,
            None,
        ),
    };
    let mut active = std::collections::BTreeSet::new();
    if let Some(activation_id) = head.prepared_activation_id()
        && (matches!(maintenance, Maintenance::Background(recent) if recent.confirms(router, &head))
            || resolve_prepared_activation(router, &head, activation_id).await?)
    {
        active.insert(activation_id.to_owned());
    }
    let visible = head.visible(&active).clone();
    let visible = if root.linked_refs() {
        visible.linked_base(router, root, ref_name).await?
    } else {
        ref_state_at_checkpoint(root, ref_name, visible, &path)?
    };
    Ok(RefHeadSnapshot {
        head,
        visible,
        etag,
    })
}

/// Resolve a verified visible ref state against the root's checkpoint.
/// Reject a frontier that does not extend the compacted ref position.
pub fn ref_state_at_checkpoint(
    root: &RepositoryRoot,
    ref_name: &str,
    visible: crab_metadata::capsule_protocol::CapsuleRefState,
    path: &Path,
) -> Result<crab_metadata::capsule_protocol::CapsuleRefState> {
    if visible.is_linked() {
        return Err(WriteError::CorruptObject {
            path: path.to_string(),
            reason: "linked ref history requires a format-3 capture".into(),
        });
    }
    let visible = match root.compacted_ref_transactions().get(ref_name) {
        Some(compacted) => {
            let position = visible
                .frontier()
                .iter()
                .position(|pointer| pointer.transaction_ids().iter().any(|id| id == compacted));
            let frontier = match position {
                Some(position) => {
                    let compacted_pointer = &visible.frontier()[position];
                    let suffix_start = position
                        + usize::from(
                            compacted_pointer.transaction_ids().last() == Some(compacted),
                        );
                    visible.frontier()[suffix_start..].to_vec()
                }
                None if visible.checkpoint_transaction_id() == Some(compacted.as_str()) => {
                    visible.frontier().to_vec()
                }
                None => {
                    return Err(WriteError::CorruptObject {
                        path: path.to_string(),
                        reason: "ref head does not extend its checkpoint transaction".to_owned(),
                    });
                }
            };
            let transaction_id = frontier
                .last()
                .and_then(|pointer| pointer.transaction_ids().last())
                .cloned();
            if transaction_id.as_deref().or(Some(compacted.as_str())) != visible.transaction_id() {
                return Err(WriteError::CorruptObject {
                    path: path.to_string(),
                    reason: "ref head suffix does not reach its visible transaction".to_owned(),
                });
            }
            crab_metadata::capsule_protocol::CapsuleRefState::from_checkpoint(
                compacted.to_owned(),
                visible.oid().map(str::to_owned),
                visible.peeled_oid().map(str::to_owned),
                transaction_id,
                frontier,
            )?
        }
        None if visible.checkpoint_transaction_id().is_none() => visible,
        None => {
            return Err(WriteError::CorruptObject {
                path: path.to_string(),
                reason: "ref head names a checkpoint absent from the repository root".to_owned(),
            });
        }
    };
    Ok(visible)
}

async fn resolve_prepared_activation(
    router: &StoreLayout<Store>,
    head: &CapsuleRefHead,
    activation_id: &str,
) -> Result<bool> {
    let candidate = head.visible(&std::collections::BTreeSet::from(
        [activation_id.to_owned()],
    ));
    let path = router.capsule_transaction_path(activation_id);
    loop {
        let (body, etag) = router
            .store()
            .get_with_etag_bounded(
                &path,
                crab_metadata::capsule_protocol::MAX_CAPSULE_TRANSACTION_RECORD_BYTES,
            )
            .await?;
        let record = crab_metadata::capsule_protocol::CapsuleTransactionRecord::decode(&body)?;
        if record.activation_id() != activation_id
            || candidate
                .transaction_id()
                .is_none_or(|id| !record.matches_ref(head.ref_name(), id))
        {
            return Err(WriteError::CorruptObject {
                path: path.to_string(),
                reason: "transaction record does not match its prepared ref".to_owned(),
            });
        }
        match record.status() {
            crab_metadata::capsule_protocol::CapsuleTransactionStatus::Committed => {
                let marker_path = router.capsule_committed_transaction_path(activation_id);
                let marker = router
                    .store()
                    .get_with_etag_bounded(
                        &marker_path,
                        crab_metadata::capsule_protocol::MAX_CAPSULE_TRANSACTION_RECORD_BYTES,
                    )
                    .await;
                let (marker, _) = match marker {
                    Ok(marker) => marker,
                    Err(StorageError::NotFound { .. }) => {
                        let body = record.encode()?;
                        let created = router
                            .store()
                            .put_if_absent_verified(&marker_path, body.clone())
                            .await
                            .map_err(|source| WriteError::CapsuleCommitUncertain {
                                transaction_id: record.transaction_id().to_owned(),
                                source: Box::new(source),
                                verification: None,
                            })?;
                        if !created {
                            let (actual, _) = router
                                .store()
                                .get_with_etag_bounded(
                                    &marker_path,
                                    crab_metadata::capsule_protocol::MAX_CAPSULE_TRANSACTION_RECORD_BYTES,
                                )
                                .await?;
                            if actual != body {
                                return Err(WriteError::CorruptObject {
                                    path: marker_path.to_string(),
                                    reason:
                                        "committed marker conflicts with its transaction record"
                                            .to_owned(),
                                });
                            }
                        }
                        return Ok(true);
                    }
                    Err(source) => {
                        return Err(WriteError::CapsuleCommitUncertain {
                            transaction_id: record.transaction_id().to_owned(),
                            source: Box::new(source),
                            verification: None,
                        });
                    }
                };
                let marker =
                    crab_metadata::capsule_protocol::CapsuleTransactionRecord::decode(&marker)?;
                if marker != record {
                    return Err(WriteError::CorruptObject {
                        path: marker_path.to_string(),
                        reason: "committed marker does not match its transaction record".to_owned(),
                    });
                }
                return Ok(true);
            }
            crab_metadata::capsule_protocol::CapsuleTransactionStatus::Aborted => {
                return Ok(false);
            }
            crab_metadata::capsule_protocol::CapsuleTransactionStatus::Preparing => {
                let aborted = record.abort()?;
                match router.store().update(&path, aborted.encode()?, etag).await {
                    Ok(_) => return Ok(false),
                    Err(StorageError::StateConflict { .. }) => continue,
                    Err(source) => {
                        let (actual, _) = match router
                            .store()
                            .get_with_etag_bounded(
                                &path,
                                crab_metadata::capsule_protocol::MAX_CAPSULE_TRANSACTION_RECORD_BYTES,
                            )
                            .await
                        {
                            Ok(actual) => actual,
                            Err(_) => return Err(source.into()),
                        };
                        let actual =
                            crab_metadata::capsule_protocol::CapsuleTransactionRecord::decode(
                                &actual,
                            )?;
                        if actual != record.commit()?
                            && actual != record.abort()?
                            && actual != record
                        {
                            return Err(WriteError::CorruptObject {
                                path: path.to_string(),
                                reason: "transaction changed during abort".to_owned(),
                            });
                        }
                        return match actual.status() {
                            crab_metadata::capsule_protocol::CapsuleTransactionStatus::Committed => Ok(true),
                            crab_metadata::capsule_protocol::CapsuleTransactionStatus::Aborted => Ok(false),
                            crab_metadata::capsule_protocol::CapsuleTransactionStatus::Preparing => Err(source.into()),
                        };
                    }
                }
            }
        }
    }
}

async fn prepare_ref_successor(
    router: &StoreLayout<Store>,
    snapshot: RefHeadSnapshot,
    edit: &crab_metadata::capsule_protocol::CapsuleRefEdit,
    transaction_id: &str,
    leaf: &CapsulePointer,
    known_leaf: Option<&CapsuleRun>,
    generation: u64,
) -> Result<(PreparedRefHead, Option<CapsuleRun>)> {
    let (head, compacted) = build_ref_successor(
        router,
        snapshot,
        edit,
        transaction_id,
        leaf,
        known_leaf,
        &Default::default(),
    )
    .await?;
    if compacted.is_some() {
        retain_sources(router, &head, generation).await?;
    }
    Ok((head, compacted))
}

async fn build_ref_successor(
    router: &StoreLayout<Store>,
    snapshot: RefHeadSnapshot,
    edit: &crab_metadata::capsule_protocol::CapsuleRefEdit,
    transaction_id: &str,
    leaf: &CapsulePointer,
    // The immutable leaf owns the full object/member admission map. Sharing it
    // avoids copying repository-sized evidence once for every edited ref. A
    // streamed leaf is already stored, so compaction reads it like any source.
    known_leaf: Option<&CapsuleRun>,
    recent: &compaction::RecentLeaves,
) -> Result<(PreparedRefHead, Option<CapsuleRun>)> {
    if snapshot.visible.is_linked() {
        let state = snapshot.visible.append_linked(
            edit,
            transaction_id,
            leaf,
            known_leaf.map(CapsuleRun::ref_history),
        )?;
        let candidate = snapshot.head.commit(state)?;
        return Ok((
            PreparedRefHead {
                original: snapshot,
                candidate,
            },
            None,
        ));
    }
    let mut frontier = snapshot.visible.frontier().to_vec();
    frontier.push(leaf.clone());
    let compacted = compact_ref_frontier(router, &mut frontier, known_leaf, recent).await?;
    Ok((
        successor(snapshot, edit, transaction_id, frontier)?,
        compacted,
    ))
}

fn successor(
    snapshot: RefHeadSnapshot,
    edit: &crab_metadata::capsule_protocol::CapsuleRefEdit,
    transaction_id: &str,
    frontier: Vec<CapsulePointer>,
) -> Result<PreparedRefHead> {
    let state = snapshot.visible.successor(
        edit.new_oid().map(str::to_owned),
        edit.peeled_oid().map(str::to_owned),
        transaction_id.to_owned(),
        frontier,
    )?;
    let candidate = snapshot.head.commit(state)?;
    Ok(PreparedRefHead {
        original: snapshot,
        candidate,
    })
}

async fn retain_sources(
    router: &StoreLayout<Store>,
    head: &PreparedRefHead,
    generation: u64,
) -> Result<()> {
    let remaining = head
        .candidate
        .visible(&Default::default())
        .frontier()
        .iter()
        .map(CapsulePointer::hash)
        .collect::<std::collections::BTreeSet<_>>();
    let retired = head
        .original
        .visible
        .frontier()
        .iter()
        .filter(|pointer| !remaining.contains(pointer.hash()))
        .cloned()
        .collect::<Vec<_>>();
    // Captured catalog/visibility readers still address the old immutable
    // bodies. Publish their lifetime before any replacement ref CAS can hide them.
    crab_metadata::capsule_protocol::retain_capsule_sources(
        router,
        head.candidate.ref_name(),
        generation,
        &retired,
    )
    .await
    .map_err(|error| match error {
        // Retry a mutable head race before ref visibility by refreshing
        // admission. Conflicting immutable segment bytes must remain terminal.
        crab_metadata::error::MetadataError::Storage {
            source: StorageError::StateConflict { path },
        } if object_store::path::Path::from(path.as_str())
            .prefix_matches(&router.capsule_source_heads_prefix()) =>
        {
            WriteError::RefChanged {
                ref_name: head.candidate.ref_name().to_owned(),
                path,
            }
        }
        error => error.into(),
    })?;
    Ok(())
}

async fn upload_immutable_runs(router: &StoreLayout<Store>, runs: Vec<CapsuleRun>) -> Result<()> {
    let mut unique = std::collections::BTreeMap::new();
    for run in runs {
        match unique.get(run.hash()) {
            Some(existing) if existing != &run => {
                return Err(WriteError::Internal(
                    "capsule run hash names conflicting bodies".to_owned(),
                ));
            }
            Some(_) => {}
            None => {
                unique.insert(run.hash().to_owned(), run);
            }
        }
    }
    try_join_all(unique.into_values().map(|run| async move {
        router
            .store()
            .put_if_absent_verified(&router.capsule_path(run.hash()), run.bytes().clone())
            .await
    }))
    .await?;
    Ok(())
}

async fn commit_single_ref(
    router: &StoreLayout<Store>,
    prepared: PreparedRefHead,
) -> Result<(CapsuleRefHead, ETag)> {
    let transaction_id = prepared
        .candidate
        .visible(&std::collections::BTreeSet::new())
        .transaction_id()
        .ok_or_else(|| {
            WriteError::Internal("single-ref publication has no transaction identity".to_owned())
        })?
        .to_owned();
    match write_ref_head(router, &prepared.original, &prepared.candidate).await {
        Ok(etag) => Ok((prepared.candidate, etag)),
        Err(WriteError::Storage(source)) => Err(WriteError::CapsuleCommitUncertain {
            transaction_id,
            source: Box::new(source),
            verification: None,
        }),
        Err(error) => Err(error),
    }
}

async fn commit_multi_ref(
    router: &StoreLayout<Store>,
    transaction_id: &str,
    activation_id: &str,
    prepared: Vec<PreparedRefHead>,
    check: Option<&VisibilityCheck<'_>>,
    observer: Option<(&RootRecord, &ActivationObserver<'_>)>,
) -> Result<()> {
    let record = crab_metadata::capsule_protocol::CapsuleTransactionRecord::preparing(
        activation_id.to_owned(),
        transaction_id.to_owned(),
    )?;
    commit_record(router, record, prepared, &[], check, observer)
        .await
        .map(drop)
}

async fn create_preparation(
    router: &StoreLayout<Store>,
    path: &Path,
    preparing: &crab_metadata::capsule_protocol::CapsuleTransactionRecord,
) -> Result<ETag> {
    let preparing_body = preparing.encode()?;
    match router
        .store()
        .create_strict_with_etag(path, preparing_body.clone())
        .await
    {
        Ok(etag) => Ok(etag),
        Err(source) => match router
            .store()
            .get_with_etag_bounded(path, preparing_body.len() as u64)
            .await
        {
            Ok((actual, etag)) if actual == preparing_body => Ok(etag),
            _ => Err(source.into()),
        },
    }
}

async fn commit_record(
    router: &StoreLayout<Store>,
    preparing: crab_metadata::capsule_protocol::CapsuleTransactionRecord,
    prepared: Vec<PreparedRefHead>,
    plans: &[CapsuleTransaction],
    check: Option<&VisibilityCheck<'_>>,
    observer: Option<(&RootRecord, &ActivationObserver<'_>)>,
) -> Result<crab_metadata::capsule_protocol::CapsuleTransactionRecord> {
    let activation_id = preparing.activation_id();
    let transaction_id = preparing.transaction_id();
    let conflict_ref = prepared
        .first()
        .map(|item| item.original.head.ref_name().to_owned())
        .ok_or_else(|| WriteError::Internal("multi-ref publication has no refs".to_owned()))?;
    let path = router.capsule_transaction_path(activation_id);
    // Neither write exposes a successor. Drain both before staging any
    // head, so even a partial intent failure cannot publish a subset.
    let (record, intents) = tokio::join!(
        create_preparation(router, &path, &preparing),
        group::intents(router, plans, activation_id),
    );
    let record_etag = record?;
    if let Err(error) = intents {
        abort_transaction(router, &path, &preparing, record_etag).await;
        return Err(error);
    }
    let (written, error) = ref_commit::write_heads(router, activation_id, prepared).await;
    let error = match (error, check) {
        (None, Some(check)) => check().await.err(),
        (error, _) => error,
    };
    let error = match (error, observer) {
        (None, Some((base, save))) => save(ActivationFrontier {
            activation: activation_id,
            transaction: transaction_id,
            base,
            written: &written,
        })
        .await
        .err(),
        (error, _) => error,
    };
    if let Some(error) = error {
        // Prepared heads remain invisible until the activation record commits.
        // Drain every preparation write and abort before conditional cleanup.
        abort_transaction(router, &path, &preparing, record_etag).await;
        rollback_ref_heads(router, &written).await;
        return Err(error);
    }

    let committed = preparing.commit()?;
    let committed_body = committed.encode()?;
    if let Err(source) = router
        .store()
        .update(&path, committed_body.clone(), record_etag)
        .await
    {
        let actual = router
            .store()
            .get_with_etag_bounded(
                &path,
                crab_metadata::capsule_protocol::MAX_CAPSULE_TRANSACTION_RECORD_BYTES,
            )
            .await;
        match actual {
            Ok((actual, _)) if actual == committed_body => {}
            Ok((actual, _)) => {
                let actual =
                    crab_metadata::capsule_protocol::CapsuleTransactionRecord::decode(&actual)?;
                if actual == preparing.abort()? {
                    rollback_ref_heads(router, &written).await;
                    return Err(WriteError::RefChanged {
                        ref_name: conflict_ref,
                        path: path.to_string(),
                    });
                }
                return Err(WriteError::CapsuleCommitUncertain {
                    transaction_id: transaction_id.to_owned(),
                    source: Box::new(source),
                    verification: None,
                });
            }
            Err(verification) => {
                // A delayed provider CAS can still commit. Keep its prepared
                // heads until a durable abort proves it cannot become visible.
                return Err(WriteError::CapsuleCommitUncertain {
                    transaction_id: transaction_id.to_owned(),
                    source: Box::new(source),
                    verification: Some(Box::new(verification.into())),
                });
            }
        }
    }

    let marker_path = router.capsule_committed_transaction_path(activation_id);
    let marker_created = match router
        .store()
        .put_if_absent_verified(&marker_path, committed_body.clone())
        .await
    {
        Ok(created) => created,
        Err(source) => {
            return Err(WriteError::CapsuleCommitUncertain {
                transaction_id: transaction_id.to_owned(),
                source: Box::new(source),
                verification: None,
            });
        }
    };
    if !marker_created {
        let (actual, _) = router
            .store()
            .get_with_etag_bounded(
                &marker_path,
                crab_metadata::capsule_protocol::MAX_CAPSULE_TRANSACTION_RECORD_BYTES,
            )
            .await
            .map_err(|source| WriteError::CapsuleCommitUncertain {
                transaction_id: transaction_id.to_owned(),
                source: Box::new(source),
                verification: None,
            })?;
        if actual != committed_body {
            return Err(WriteError::CorruptObject {
                path: marker_path.to_string(),
                reason: "committed marker conflicts with its transaction record".to_owned(),
            });
        }
    }

    // Prepared heads remain in two-version form. Readers resolve this atomic
    // record once while double-collecting head versions, preserving all-old/all-new.
    Ok(committed)
}

fn activation_id(transaction_id: &str) -> String {
    let mut hasher = blake3::Hasher::new_derive_key("crab capsule activation id v2");
    hasher.update(transaction_id.as_bytes());
    hasher.update(uuid::Uuid::now_v7().as_bytes());
    hasher.finalize().to_hex().to_string()
}

fn coordinated_activation_id(transaction_id: &str, run_hash: &str) -> String {
    let mut hasher = blake3::Hasher::new_derive_key("crab coordinated capsule activation v2");
    hasher.update(transaction_id.as_bytes());
    hasher.update(run_hash.as_bytes());
    hasher.finalize().to_hex().to_string()
}

async fn abort_transaction(
    router: &StoreLayout<Store>,
    path: &object_store::path::Path,
    preparing: &crab_metadata::capsule_protocol::CapsuleTransactionRecord,
    etag: ETag,
) {
    let result = match preparing.abort().and_then(|record| record.encode()) {
        Ok(body) => router.store().update(path, body, etag).await,
        Err(error) => {
            tracing::warn!(%error, "could not encode capsule transaction abort");
            return;
        }
    };
    if let Err(error) = result {
        tracing::warn!(%error, "capsule transaction abort needs reconciliation");
    }
}

async fn write_ref_head(
    router: &StoreLayout<Store>,
    original: &RefHeadSnapshot,
    candidate: &crab_metadata::capsule_protocol::CapsuleRefHead,
) -> Result<ETag> {
    let path = router.capsule_ref_head_path(
        &crab_metadata::capsule_protocol::capsule_ref_name_key(original.head.ref_name()),
    );
    let body = candidate.encode()?;
    let original_body = original.head.encode()?;
    let read_bound = body.len().max(original_body.len()) as u64;
    crab_storage::retry(&crab_storage::RetryPolicy::DEFAULT, || async {
        let result = match &original.etag {
            Some(etag) => {
                router
                    .store()
                    .update(&path, body.clone(), etag.clone())
                    .await
            }
            None => {
                router
                    .store()
                    .create_strict_with_etag(&path, body.clone())
                    .await
            }
        };
        let source = match result {
            Ok(etag) => return Ok(Ok(etag)),
            Err(source) => source,
        };
        // Retry only after proving the original state is unchanged. Reusing its
        // conditional token cannot overwrite another writer, even if an earlier
        // request commits late. Unreadable or different state stays terminal.
        match router
            .store()
            .get_with_etag_bounded(&path, read_bound)
            .await
        {
            Ok((actual, etag)) if actual == body => Ok(Ok(etag)),
            Ok(_) if matches!(source, StorageError::StateConflict { .. }) => {
                Ok(Err(WriteError::RefChanged {
                    ref_name: original.head.ref_name().to_owned(),
                    path: path.to_string(),
                }))
            }
            Ok((actual, _)) if actual == original_body => Err(source),
            Err(StorageError::NotFound { .. })
                if original.etag.is_none()
                    && !matches!(source, StorageError::StateConflict { .. }) =>
            {
                Err(source)
            }
            _ => Ok(Err(source.into())),
        }
    })
    .await?
}

async fn rollback_ref_heads(
    router: &StoreLayout<Store>,
    written: &[(
        RefHeadSnapshot,
        crab_metadata::capsule_protocol::CapsuleRefHead,
        ETag,
    )],
) {
    for (original, candidate, etag) in written.iter().rev() {
        let path = router.capsule_ref_head_path(
            &crab_metadata::capsule_protocol::capsule_ref_name_key(original.head.ref_name()),
        );
        // A rollback must not restore a revoked grant (or its old ETag).
        let mut restored = original.head.clone();
        restored.set_direct_grant(None);
        let result = match restored.encode() {
            Ok(body) => router.store().update(&path, body, etag.clone()).await,
            Err(error) => {
                tracing::warn!(ref_name = %original.head.ref_name(), %error, "could not encode capsule ref-head rollback");
                continue;
            }
        };
        if let Err(error) = result {
            tracing::warn!(ref_name = %candidate.ref_name(), %error, "capsule ref-head rollback needs repair");
        }
    }
}

/// Publish a metadata-only layered checkpoint and atomically replace the
/// covered root's frontier.
///
/// The caller verifies the replacement dependency closure and retains all literal
/// OID/length evidence; this publisher authenticates structure and exact root CAS.
pub async fn publish_layered_checkpoint(
    router: &StoreLayout<Store>,
    base: RootSnapshot,
    checkpoint: &LayeredCheckpoint,
) -> Result<RootSnapshot> {
    publish_checkpoint_observed(router, base, checkpoint, None, None).await
}

/// Publish a layered checkpoint and fold exact captured per-ref positions.
///
/// The caller preserves captured literal OID/length evidence and verifies native
/// dependency closure before replacing the catalog.
pub async fn publish_ref_layered_checkpoint(
    router: &StoreLayout<Store>,
    base: RootSnapshot,
    checkpoint: &LayeredCheckpoint,
    refs: std::collections::BTreeMap<String, String>,
    peeled_refs: std::collections::BTreeMap<String, String>,
    compacted_ref_transactions: std::collections::BTreeMap<String, String>,
    capsule_runs: Vec<CapsulePointer>,
) -> Result<RootSnapshot> {
    publish_checkpoint_observed(
        router,
        base,
        checkpoint,
        Some(CheckpointFrontier {
            refs,
            peeled_refs,
            compacted_ref_transactions,
            capsule_runs,
        }),
        None,
    )
    .await
}

/// The exact ref values, transaction positions and runs folded into a checkpoint.
pub struct CheckpointFrontier {
    pub refs: std::collections::BTreeMap<String, String>,
    pub peeled_refs: std::collections::BTreeMap<String, String>,
    pub compacted_ref_transactions: std::collections::BTreeMap<String, String>,
    pub capsule_runs: Vec<CapsulePointer>,
}

/// Observe the exact candidate before a root CAS and acknowledge its committed version.
pub trait RootTransitionObserver: Send + Sync {
    fn prepare<'a>(
        &'a self,
        before: &'a RootSnapshot,
        candidate: &'a RootRecord,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>>;

    fn committed<'a>(
        &'a self,
        before: &'a RootSnapshot,
        after: &'a RootSnapshot,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>>;
}

/// Publish a verified checkpoint with optional durable evidence at the root CAS.
pub async fn publish_checkpoint_observed(
    router: &StoreLayout<Store>,
    base: RootSnapshot,
    checkpoint: &LayeredCheckpoint,
    frontier: Option<CheckpointFrontier>,
    observer: Option<&dyn RootTransitionObserver>,
) -> Result<RootSnapshot> {
    publish_checkpoint_inner(router, base, checkpoint, frontier, None, observer).await
}

async fn publish_checkpoint_inner(
    router: &StoreLayout<Store>,
    base: RootSnapshot,
    checkpoint: &LayeredCheckpoint,
    ref_state: Option<CheckpointFrontier>,
    upgrade_epoch: Option<String>,
    observer: Option<&dyn RootTransitionObserver>,
) -> Result<RootSnapshot> {
    let format_upgrade = upgrade_epoch.is_some();
    if format_upgrade {
        if base.record().root().format() >= 3 {
            return Err(WriteError::Internal(
                "repository already uses the newest format".into(),
            ));
        }
    } else {
        base.record().root().require_current_format()?;
    }
    if let Some(fence) = base.record().root().gc_fence() {
        return Err(WriteError::CapsuleGcFenced {
            fence_id: fence.id().to_owned(),
            expires_at_unix: fence.expires_at_unix(),
        });
    }
    if checkpoint.covered_generation() != base.record().root().generation()
        || checkpoint.covered_root_digest() != base.record().digest()
    {
        return Err(WriteError::CorruptObject {
            path: "capsule-protocol checkpoint".to_owned(),
            reason: "checkpoint does not cover the exact CAS base".to_owned(),
        });
    }
    let pointer = checkpoint.pointer()?;
    if let Some(state) = &ref_state {
        let retained_transactions = state
            .capsule_runs
            .iter()
            .flat_map(|run| run.transaction_ids())
            .collect::<std::collections::BTreeSet<_>>();
        let missing = state
            .compacted_ref_transactions
            .iter()
            .find(|(ref_name, transaction_id)| {
                base.record()
                    .root()
                    .compacted_ref_transactions()
                    .get(*ref_name)
                    != Some(*transaction_id)
                    && !retained_transactions.contains(transaction_id)
            });
        if let Some((ref_name, _)) = missing {
            return Err(WriteError::CorruptObject {
                path: "capsule-protocol checkpoint".to_owned(),
                reason: format!(
                    "checkpoint advances {ref_name} without retaining its transaction capsule"
                ),
            });
        }
    }
    let history_state = match &ref_state {
        Some(state) => Some(HistorySegmentState::new(
            state.refs.clone(),
            state.peeled_refs.clone(),
            base.record().root().head().to_owned(),
            state.compacted_ref_transactions.clone(),
            state.capsule_runs.clone(),
        )),
        None if !base.record().root().capsule_frontier().is_empty() => {
            Some(HistorySegmentState::new(
                base.record().root().refs().clone(),
                base.record().root().peeled_refs().clone(),
                base.record().root().head().to_owned(),
                base.record().root().compacted_ref_transactions().clone(),
                base.record().root().capsule_frontier().to_vec(),
            ))
        }
        None => None,
    };
    let history = history_state
        .map(|state| {
            HistorySegment::build(
                pointer.clone(),
                base.record().root().history().cloned(),
                state,
            )
        })
        .transpose()?;
    let history_pointer = history.as_ref().map(HistorySegment::pointer).transpose()?;
    let is_ref_checkpoint = ref_state.is_some();
    let next = match ref_state {
        Some(state) => {
            let history_pointer = history_pointer.ok_or_else(|| {
                WriteError::Internal(
                    "ref checkpoint did not retain its compacted history".to_owned(),
                )
            })?;
            match upgrade_epoch {
                Some(epoch) => base.record().root().upgrade_ref_checkpoint(
                    base.record().digest(),
                    pointer,
                    history_pointer,
                    state.refs,
                    state.peeled_refs,
                    state.compacted_ref_transactions,
                    epoch,
                )?,
                None => base.record().root().install_ref_checkpoint(
                    base.record().digest(),
                    pointer,
                    history_pointer,
                    state.refs,
                    state.peeled_refs,
                    state.compacted_ref_transactions,
                )?,
            }
        }
        None => base.record().root().install_checkpoint(
            base.record().digest(),
            pointer,
            history_pointer.or_else(|| base.record().root().history().cloned()),
        )?,
    };
    let candidate = RootRecord::encode(next)?;
    let path = router.capsule_checkpoint_path(checkpoint.hash());
    // The checkpoint advertises immutable catalog roots. Their bytes must be
    // verified and durable before either checkpoint or history can expose them.
    checkpoint.publish_catalog(router).await?;
    if let Some(history) = &history {
        let history_path = router.capsule_history_segment_path(history.hash());
        tokio::try_join!(
            router
                .store()
                .put_if_absent_verified(&path, checkpoint.bytes().clone()),
            router
                .store()
                .put_if_absent_verified(&history_path, history.bytes().clone()),
        )?;
    } else {
        router
            .store()
            .put_if_absent_verified(&path, checkpoint.bytes().clone())
            .await?;
    }
    let root_path = router.capsule_root_path();
    if let Some(observer) = observer {
        observer.prepare(&base, &candidate).await?;
    }
    let committed = match router
        .store()
        .update(&root_path, candidate.bytes().clone(), base.etag().clone())
        .await
    {
        Ok(etag) if format_upgrade => Ok(base.committed_format_upgrade(candidate, etag)?),
        Ok(etag) if is_ref_checkpoint => Ok(base.committed_ref_checkpoint(candidate, etag)?),
        Ok(etag) => Ok(base.committed_checkpoint(candidate, etag)?),
        Err(StorageError::StateConflict { .. }) => Err(WriteError::CapsuleRootChanged {
            path: root_path.to_string(),
        }),
        Err(source) => {
            reconcile_checkpoint_update(router, base.record(), candidate, checkpoint.hash(), source)
                .await
        }
    }?;
    if let Some(observer) = observer {
        observer.committed(&base, &committed).await;
    }
    Ok(committed)
}

/// Atomically fence a root for one exclusive GC sweep.
pub async fn begin_gc(
    router: &StoreLayout<Store>,
    base: RootSnapshot,
    fence: crab_metadata::capsule_protocol::GcFence,
) -> Result<RootSnapshot> {
    begin_gc_observed(router, base, fence, None).await
}

/// Install a GC fence and observe the exact conditional root transition.
pub async fn begin_gc_observed(
    router: &StoreLayout<Store>,
    base: RootSnapshot,
    fence: crab_metadata::capsule_protocol::GcFence,
    observer: Option<&dyn RootTransitionObserver>,
) -> Result<RootSnapshot> {
    let fence_id = fence.id().to_owned();
    let next = base
        .record()
        .root()
        .begin_gc(base.record().digest(), fence)?;
    update_maintenance_root(
        router,
        base,
        RootRecord::encode(next)?,
        &fence_id,
        observer,
        RootSnapshot::committed_maintenance,
    )
    .await
}

/// Fence a restore and atomically invalidate every prior ref-head authority.
pub async fn begin_restore(
    router: &StoreLayout<Store>,
    base: RootSnapshot,
    fence: crab_metadata::capsule_protocol::GcFence,
    ref_epoch: String,
) -> Result<RootSnapshot> {
    let fence_id = fence.id().to_owned();
    let next = base
        .record()
        .root()
        .begin_restore(base.record().digest(), fence, ref_epoch)?;
    let candidate = RootRecord::encode(next)?;
    let root_path = router.capsule_root_path();
    match router
        .store()
        .update(&root_path, candidate.bytes().clone(), base.etag().clone())
        .await
    {
        Ok(etag) => Ok(base.committed_restore_fence(candidate, etag)?),
        Err(StorageError::StateConflict { .. }) => Err(WriteError::CapsuleRootChanged {
            path: root_path.to_string(),
        }),
        Err(source) => {
            let verification = open_root(router).await;
            match verification {
                Ok(snapshot) if snapshot.record().digest() == candidate.digest() => Ok(snapshot),
                Ok(snapshot) if snapshot.record().digest() == base.record().digest() => {
                    Err(source.into())
                }
                Ok(_) => Err(WriteError::CapsuleMaintenanceCommitUncertain {
                    fence_id,
                    source: Box::new(source),
                    verification: None,
                }),
                Err(verification) => Err(WriteError::CapsuleMaintenanceCommitUncertain {
                    fence_id,
                    source: Box::new(source),
                    verification: Some(Box::new(verification)),
                }),
            }
        }
    }
}

/// Publish one verified historical checkpoint as the new fenced repository state.
///
/// The caller merges current literal OID/length evidence into the historical
/// catalog and verifies dependencies under that merged authority before fencing.
/// Physical disaster recovery of an earlier full-root backup is a separate RPO.
pub async fn restore_checkpoint(
    router: &StoreLayout<Store>,
    base: RootSnapshot,
    checkpoint: &LayeredCheckpoint,
    refs: std::collections::BTreeMap<String, String>,
    peeled_refs: std::collections::BTreeMap<String, String>,
    head: String,
) -> Result<RootSnapshot> {
    base.record().root().require_current_format()?;
    if base.record().root().gc_fence().is_none() {
        return Err(WriteError::Internal(
            "checkpoint restore requires a GC fence".to_owned(),
        ));
    }
    if checkpoint.covered_generation() != base.record().root().generation()
        || checkpoint.covered_root_digest() != base.record().digest()
    {
        return Err(WriteError::CorruptObject {
            path: "capsule-protocol restore checkpoint".to_owned(),
            reason: "restore checkpoint does not cover the exact fenced root".to_owned(),
        });
    }
    let visibility = checkpoint
        .visibility_index(0, &"0".repeat(64), &"0".repeat(64))?
        .ok_or_else(|| WriteError::CorruptObject {
            path: checkpoint.hash().to_owned(),
            reason: "restore checkpoint has no complete Git visibility snapshot".to_owned(),
        })?;
    if visibility.ref_count() != refs.len()
        || refs.iter().any(|(name, oid)| {
            !visibility.contains_hex_in_ref(name, oid)
                || peeled_refs
                    .get(name)
                    .is_some_and(|peeled| !visibility.contains_hex_in_ref(name, peeled))
        })
    {
        return Err(WriteError::CorruptObject {
            path: checkpoint.hash().to_owned(),
            reason: "restore checkpoint visibility does not authenticate its ref tips".to_owned(),
        });
    }
    let pointer = checkpoint.pointer()?;
    checkpoint.publish_catalog(router).await?;
    router
        .store()
        .put_if_absent_verified(
            &router.capsule_checkpoint_path(checkpoint.hash()),
            checkpoint.bytes().clone(),
        )
        .await?;
    let next = base.record().root().restore_checkpoint(
        base.record().digest(),
        pointer,
        refs,
        peeled_refs,
        head,
    )?;
    let candidate = RootRecord::encode(next)?;
    let root_path = router.capsule_root_path();
    match router
        .store()
        .update(&root_path, candidate.bytes().clone(), base.etag().clone())
        .await
    {
        Ok(etag) => Ok(base.committed_restore(candidate, etag)?),
        Err(StorageError::StateConflict { .. }) => Err(WriteError::CapsuleRootChanged {
            path: root_path.to_string(),
        }),
        Err(source) => {
            let verification = open_root(router).await;
            match verification {
                Ok(snapshot) if snapshot.record().digest() == candidate.digest() => Ok(snapshot),
                Ok(snapshot) if snapshot.record().digest() == base.record().digest() => {
                    Err(source.into())
                }
                Ok(_) => Err(WriteError::CapsuleCheckpointCommitUncertain {
                    checkpoint_hash: checkpoint.hash().to_owned(),
                    source: Box::new(source),
                    verification: None,
                }),
                Err(verification) => Err(WriteError::CapsuleCheckpointCommitUncertain {
                    checkpoint_hash: checkpoint.hash().to_owned(),
                    source: Box::new(source),
                    verification: Some(Box::new(verification)),
                }),
            }
        }
    }
}

/// Atomically clear the exact GC fence after a sweep.
pub async fn end_gc(
    router: &StoreLayout<Store>,
    base: RootSnapshot,
    fence_id: &str,
) -> Result<RootSnapshot> {
    end_gc_observed(router, base, fence_id, None).await
}

/// Clear the exact GC fence and observe the conditional root transition.
pub async fn end_gc_observed(
    router: &StoreLayout<Store>,
    base: RootSnapshot,
    fence_id: &str,
    observer: Option<&dyn RootTransitionObserver>,
) -> Result<RootSnapshot> {
    let next = base
        .record()
        .root()
        .end_gc(base.record().digest(), fence_id)?;
    update_maintenance_root(
        router,
        base,
        RootRecord::encode(next)?,
        fence_id,
        observer,
        RootSnapshot::committed_maintenance,
    )
    .await
}

/// Publish a rebuilt retained-history chain and atomically replace its root pointer.
pub async fn replace_history(
    router: &StoreLayout<Store>,
    base: RootSnapshot,
    segments: &[HistorySegment],
) -> Result<RootSnapshot> {
    replace_history_observed(router, base, segments, None).await
}

/// Rebuild the selected newest-first history as a self-contained chain.
pub fn rebuild_history_chain(retained: &[HistorySegment]) -> Result<Vec<HistorySegment>> {
    let mut previous = None;
    let mut rebuilt = Vec::with_capacity(retained.len());
    for segment in retained.iter().rev() {
        let state = crab_metadata::capsule_protocol::HistorySegmentState::new(
            segment.refs().clone(),
            segment.peeled_refs().clone(),
            segment.head().to_owned(),
            segment.compacted_ref_transactions().clone(),
            segment.capsule_runs().to_vec(),
        );
        let replacement = HistorySegment::build(segment.checkpoint().clone(), previous, state)?;
        previous = Some(replacement.pointer()?);
        rebuilt.push(replacement);
    }
    rebuilt.reverse();
    Ok(rebuilt)
}

/// Replace retained history and observe the candidate and its exact committed root.
pub async fn replace_history_observed(
    router: &StoreLayout<Store>,
    base: RootSnapshot,
    segments: &[HistorySegment],
    observer: Option<&dyn RootTransitionObserver>,
) -> Result<RootSnapshot> {
    base.record().root().require_current_format()?;
    let fence = base.record().root().gc_fence().ok_or_else(|| {
        WriteError::Internal("history replacement requires a GC fence".to_owned())
    })?;
    let newest = segments
        .first()
        .ok_or_else(|| WriteError::Internal("history replacement cannot be empty".to_owned()))?;
    if base.record().root().checkpoint() != Some(newest.checkpoint()) {
        return Err(WriteError::CorruptObject {
            path: "capsule-protocol history".to_owned(),
            reason: "rebuilt history does not retain the current checkpoint frontier".to_owned(),
        });
    }
    for pair in segments.windows(2) {
        if pair[0].previous() != Some(&pair[1].pointer()?) {
            return Err(WriteError::CorruptObject {
                path: "capsule-protocol history".to_owned(),
                reason: "rebuilt history chain is not contiguous".to_owned(),
            });
        }
    }
    if segments
        .last()
        .is_some_and(|segment| segment.previous().is_some())
    {
        return Err(WriteError::CorruptObject {
            path: "capsule-protocol history".to_owned(),
            reason: "rebuilt history chain does not terminate".to_owned(),
        });
    }
    let writes: Vec<_> = segments
        .iter()
        .map(|segment| {
            (
                router.capsule_history_segment_path(segment.hash()),
                segment.bytes().clone(),
            )
        })
        .collect();
    let store = router.store().clone();
    futures_util::stream::iter(writes)
        .map(move |(path, bytes)| {
            let store = store.clone();
            async move { store.put_if_absent_verified(&path, bytes).await }
        })
        .buffer_unordered(16)
        .try_collect::<Vec<_>>()
        .await?;
    let next = base
        .record()
        .root()
        .replace_history(base.record().digest(), newest.pointer()?)?;
    let fence_id = fence.id().to_owned();
    update_maintenance_root(
        router,
        base,
        RootRecord::encode(next)?,
        &fence_id,
        observer,
        RootSnapshot::committed_history,
    )
    .await
}

async fn update_maintenance_root(
    router: &StoreLayout<Store>,
    base: RootSnapshot,
    candidate: RootRecord,
    fence_id: &str,
    observer: Option<&dyn RootTransitionObserver>,
    bind: fn(&RootSnapshot, RootRecord, ETag) -> crab_metadata::error::Result<RootSnapshot>,
) -> Result<RootSnapshot> {
    let root_path = router.capsule_root_path();
    if let Some(observer) = observer {
        observer.prepare(&base, &candidate).await?;
    }
    let committed = match router
        .store()
        .update(&root_path, candidate.bytes().clone(), base.etag().clone())
        .await
    {
        Ok(etag) => Ok(bind(&base, candidate, etag)?),
        Err(StorageError::StateConflict { .. }) => Err(WriteError::CapsuleRootChanged {
            path: root_path.to_string(),
        }),
        Err(source) => {
            let verification = open_root(router).await;
            match verification {
                Ok(snapshot) if snapshot.record().digest() == candidate.digest() => Ok(snapshot),
                Ok(snapshot) if snapshot.record().digest() == base.record().digest() => {
                    Err(source.into())
                }
                Ok(_) => Err(WriteError::CapsuleMaintenanceCommitUncertain {
                    fence_id: fence_id.to_owned(),
                    source: Box::new(source),
                    verification: None,
                }),
                Err(verification) => Err(WriteError::CapsuleMaintenanceCommitUncertain {
                    fence_id: fence_id.to_owned(),
                    source: Box::new(source),
                    verification: Some(Box::new(verification)),
                }),
            }
        }
    }?;
    if let Some(observer) = observer {
        observer.committed(&base, &committed).await;
    }
    Ok(committed)
}

fn validate_capsule_binding(
    base: &RootSnapshot,
    transaction: &CapsuleTransaction,
    capsule: &Capsule,
) -> Result<()> {
    base.record().root().require_current_format()?;
    if let Some(fence) = base.record().root().gc_fence() {
        return Err(WriteError::CapsuleGcFenced {
            fence_id: fence.id().to_owned(),
            expires_at_unix: fence.expires_at_unix(),
        });
    }
    if transaction.base_root_digest() != base.record().digest()
        || capsule.base_root_digest() != base.record().digest()
        || capsule.transaction_id() != transaction.id()?
    {
        return Err(WriteError::CorruptObject {
            path: "capsule-protocol capsule".to_owned(),
            reason: "capsule, transaction, and advertised root are not cryptographically bound"
                .to_owned(),
        });
    }
    Ok(())
}

async fn reconcile_checkpoint_update(
    router: &StoreLayout<Store>,
    base: &RootRecord,
    candidate: RootRecord,
    checkpoint_hash: &str,
    source: StorageError,
) -> Result<RootSnapshot> {
    let verification = open_root(router).await;
    match verification {
        Ok(snapshot) if snapshot.record().digest() == candidate.digest() => Ok(snapshot),
        Ok(snapshot) if snapshot.record().digest() == base.digest() => Err(source.into()),
        Ok(_) => Err(WriteError::CapsuleCheckpointCommitUncertain {
            checkpoint_hash: checkpoint_hash.to_owned(),
            source: Box::new(source),
            verification: None,
        }),
        Err(verification) => Err(WriteError::CapsuleCheckpointCommitUncertain {
            checkpoint_hash: checkpoint_hash.to_owned(),
            source: Box::new(source),
            verification: Some(Box::new(verification)),
        }),
    }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, clippy::expect_used, reason = "test assertions")]
mod tests;
