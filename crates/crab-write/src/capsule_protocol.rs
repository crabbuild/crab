//! Capsule publication through independently mutable ref heads and transaction records.

use std::{future::Future, pin::Pin, time::Instant};

use bytes::Bytes;
use crab_metadata::capsule_protocol::{
    Capsule, CapsulePointer, CapsuleRefHead, CapsuleRun, CapsuleTransaction, HistorySegment,
    HistorySegmentState, LayeredCheckpoint, RepositoryRoot, RootRecord, create_root, load_root,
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
    match capsule_member_oids(&capsule) {
        Ok(member_oids) => Ok(CapsuleRun::leaf_with_member_oids(capsule, member_oids)?),
        Err(WriteError::GitLocator(_)) => Ok(CapsuleRun::leaf(capsule)?),
        Err(error) => Err(error),
    }
}

/// Initialize a capsule-protocol repository with one unborn generation-zero root.
pub async fn initialize(
    router: &StoreLayout<Store>,
    repository_id: &str,
    head: &str,
) -> Result<RootSnapshot> {
    let record = RootRecord::encode(RepositoryRoot::initial(repository_id, head)?)?;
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

/// Prepare publication using ref-head versions already captured by push admission.
pub async fn prepare_publication_with_ref_head_bases(
    router: &StoreLayout<Store>,
    base: RootSnapshot,
    transaction: &CapsuleTransaction,
    capsule: Capsule,
    push_ref_head_bases: &std::collections::BTreeMap<String, Option<(Bytes, ETag)>>,
) -> Result<PreparedCapsulePublication> {
    validate_capsule_binding(&base, transaction, &capsule)?;
    let transaction_id = transaction.id()?;
    let root = base.record().root();
    let snapshots = futures_util::stream::iter(transaction.edits().iter().cloned().map(|edit| {
        let captured = push_ref_head_bases.get(edit.ref_name()).cloned();
        async move {
            match captured {
                Some(captured) => {
                    read_ref_head_from_capture(router, root, edit.ref_name(), captured).await
                }
                None => read_ref_head(router, root, edit.ref_name()).await,
            }
        }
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
    let run = tokio::task::spawn_blocking(move || capsule_leaf_run(capsule)).await??;
    let leaf = &run;
    let pointer = &run_pointer(&run)?;
    let generation = base.record().root().generation();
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
    let uploaded = upload_immutable_runs(router, immutable_runs).await;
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
    let pointer = &CapsulePointer::new(
        run.hash(),
        run.size(),
        run.control_offset(),
        run.control_size(),
        run.footer_hash(),
        run.level(),
        run.transaction_ids(),
        run.newest_base_root_digest(),
    )?;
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
    let (run, _, transaction) = load_coordinated_publication(router, descriptor).await?;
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
        let root = verify_ref_epoch(router, &base).await?;
        return Ok(CoordinatedRepairOutcome {
            root,
            activation_id,
        });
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
    let leaf = &run;
    let pointer = &run_pointer(&run)?;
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
            && record.transaction_id() == descriptor.transaction_id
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
        && record.transaction_id() == transaction_id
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
    let path = router.capsule_ref_head_path(
        &crab_metadata::capsule_protocol::capsule_ref_name_key(ref_name),
    );
    let captured = match router.store().get_with_etag(&path).await {
        Ok((body, etag)) => Some((body, etag)),
        Err(StorageError::NotFound { .. }) => None,
        Err(source) => return Err(source.into()),
    };
    read_ref_head_from_capture(router, root, ref_name, captured).await
}

async fn read_ref_head_from_capture(
    router: &StoreLayout<Store>,
    root: &RepositoryRoot,
    ref_name: &str,
    captured: Option<(Bytes, ETag)>,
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
        && resolve_prepared_activation(router, activation_id).await?
    {
        active.insert(activation_id.to_owned());
    }
    let visible = head.visible(&active).clone();
    let visible = ref_state_at_checkpoint(root, ref_name, visible, &path)?;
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
    activation_id: &str,
) -> Result<bool> {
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
        if record.activation_id() != activation_id {
            return Err(WriteError::CorruptObject {
                path: path.to_string(),
                reason: "transaction record key does not match its activation id".to_owned(),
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
    // The immutable leaf owns the full object/member admission map. Sharing it
    // avoids copying repository-sized evidence once for every edited ref. A
    // streamed leaf is already stored, so compaction reads it like any source.
    known_leaf: Option<&CapsuleRun>,
    generation: u64,
) -> Result<(PreparedRefHead, Option<CapsuleRun>)> {
    let mut frontier = snapshot.visible.frontier().to_vec();
    frontier.push(leaf.clone());
    let compacted = compact_ref_frontier(router, &mut frontier, known_leaf).await?;
    if compacted.is_some() {
        let remaining = frontier
            .iter()
            .map(CapsulePointer::hash)
            .collect::<std::collections::BTreeSet<_>>();
        let retired = snapshot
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
            edit.ref_name(),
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
                    ref_name: edit.ref_name().to_owned(),
                    path,
                }
            }
            error => error.into(),
        })?;
    }
    let state = snapshot.visible.successor(
        edit.new_oid().map(str::to_owned),
        edit.peeled_oid().map(str::to_owned),
        transaction_id.to_owned(),
        frontier,
    )?;
    let candidate = snapshot.head.commit(state)?;
    Ok((
        PreparedRefHead {
            original: snapshot,
            candidate,
        },
        compacted,
    ))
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

async fn commit_single_ref(router: &StoreLayout<Store>, prepared: PreparedRefHead) -> Result<()> {
    let transaction_id = prepared
        .candidate
        .visible(&std::collections::BTreeSet::new())
        .transaction_id()
        .ok_or_else(|| {
            WriteError::Internal("single-ref publication has no transaction identity".to_owned())
        })?
        .to_owned();
    match write_ref_head(router, &prepared.original, &prepared.candidate).await {
        Ok(_) => Ok(()),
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
    let conflict_ref = prepared
        .first()
        .map(|item| item.original.head.ref_name().to_owned())
        .ok_or_else(|| WriteError::Internal("multi-ref publication has no refs".to_owned()))?;
    let path = router.capsule_transaction_path(activation_id);
    let preparing = crab_metadata::capsule_protocol::CapsuleTransactionRecord::preparing(
        activation_id.to_owned(),
        transaction_id.to_owned(),
    )?;
    let preparing_body = preparing.encode()?;
    let record_etag = match router
        .store()
        .create_strict_with_etag(&path, preparing_body.clone())
        .await
    {
        Ok(etag) => etag,
        Err(source) => match router
            .store()
            .get_with_etag_bounded(&path, preparing_body.len() as u64)
            .await
        {
            Ok((actual, etag)) if actual == preparing_body => etag,
            _ => return Err(source.into()),
        },
    };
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
                if actual.activation_id() == activation_id
                    && actual.transaction_id() == transaction_id
                    && actual.status()
                        == crab_metadata::capsule_protocol::CapsuleTransactionStatus::Aborted
                {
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
    Ok(())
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
        let result = match original.head.encode() {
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
        if base.record().root().format() != 1 {
            return Err(WriteError::Internal(
                "format upgrade requires a v1 repository".into(),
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
mod tests {
    use std::fmt;
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    };

    use bytes::Bytes;
    use crab_metadata::capsule_protocol::{CapsuleGitPack, CapsuleRefEdit};
    use crab_storage::{
        ImmutableWriteVerification, StorageObservation, StorageObserver, StorageOperation,
        StorageOutcome,
    };
    use futures_util::stream::BoxStream;
    use object_store::{
        CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore,
        PutMode, PutMultipartOptions, PutOptions, PutPayload, PutResult, memory::InMemory,
        path::Path,
    };

    use super::*;

    #[derive(Default)]
    struct RecordingObserver {
        observations: Mutex<Vec<StorageObservation>>,
    }

    impl StorageObserver for RecordingObserver {
        fn started(&self, _operation: StorageOperation) {}

        fn finished(&self, observation: StorageObservation) {
            self.observations.lock().unwrap().push(observation);
        }
    }

    #[derive(Debug)]
    struct LostHeadReplyStore {
        inner: Arc<dyn ObjectStore>,
        head_path: String,
        lost: AtomicBool,
        reject: AtomicBool,
        reject_once: AtomicBool,
    }

    impl fmt::Display for LostHeadReplyStore {
        fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("LostHeadReplyStore")
        }
    }

    #[async_trait::async_trait]
    impl ObjectStore for LostHeadReplyStore {
        async fn put_opts(
            &self,
            location: &Path,
            payload: PutPayload,
            options: PutOptions,
        ) -> object_store::Result<PutResult> {
            if location.as_ref() == self.head_path
                && (self.reject.load(Ordering::Acquire)
                    || self.reject_once.swap(false, Ordering::AcqRel))
                && !matches!(options.mode, PutMode::Overwrite)
            {
                return Err(object_store::Error::Generic {
                    store: "capsule-protocol-root-test",
                    source: Box::new(std::io::Error::new(
                        std::io::ErrorKind::ConnectionReset,
                        "ref-head update rejected before upstream",
                    )),
                });
            }
            let lose_reply = location.as_ref() == self.head_path
                && !matches!(options.mode, PutMode::Overwrite)
                && !self.lost.swap(true, Ordering::AcqRel);
            let result = self.inner.put_opts(location, payload, options).await?;
            if lose_reply {
                return Err(object_store::Error::Generic {
                    store: "capsule-protocol-root-test",
                    source: Box::new(std::io::Error::new(
                        std::io::ErrorKind::ConnectionReset,
                        "lost ref-head update reply",
                    )),
                });
            }
            Ok(result)
        }

        async fn get_opts(
            &self,
            location: &Path,
            options: GetOptions,
        ) -> object_store::Result<GetResult> {
            self.inner.get_opts(location, options).await
        }

        async fn put_multipart_opts(
            &self,
            location: &Path,
            options: PutMultipartOptions,
        ) -> object_store::Result<Box<dyn MultipartUpload>> {
            self.inner.put_multipart_opts(location, options).await
        }

        fn delete_stream(
            &self,
            locations: BoxStream<'static, object_store::Result<Path>>,
        ) -> BoxStream<'static, object_store::Result<Path>> {
            self.inner.delete_stream(locations)
        }

        fn list(
            &self,
            prefix: Option<&Path>,
        ) -> BoxStream<'static, object_store::Result<ObjectMeta>> {
            self.inner.list(prefix)
        }

        async fn list_with_delimiter(
            &self,
            prefix: Option<&Path>,
        ) -> object_store::Result<ListResult> {
            self.inner.list_with_delimiter(prefix).await
        }

        async fn copy_opts(
            &self,
            from: &Path,
            to: &Path,
            options: CopyOptions,
        ) -> object_store::Result<()> {
            self.inner.copy_opts(from, to, options).await
        }
    }

    fn transaction(base: &RootSnapshot, old: Option<&str>, new: &str) -> CapsuleTransaction {
        CapsuleTransaction::new(
            base.record().digest(),
            vec![CapsuleRefEdit::new(
                "refs/heads/main",
                old.map(str::to_owned),
                Some(new.to_owned()),
                None,
            )],
        )
        .unwrap()
    }

    fn multi_ref_transaction(base: &RootSnapshot) -> CapsuleTransaction {
        CapsuleTransaction::new(
            base.record().digest(),
            vec![
                CapsuleRefEdit::new("refs/heads/main", None, Some("2".repeat(40)), None),
                CapsuleRefEdit::new("refs/heads/feature", None, Some("3".repeat(40)), None),
            ],
        )
        .unwrap()
    }

    pub(super) fn capsule(transaction: &CapsuleTransaction) -> Capsule {
        Capsule::build(
            transaction,
            vec![
                CapsuleGitPack::new(
                    Bytes::from_static(b"PACK capsule-protocol test"),
                    Bytes::from_static(b"index"),
                    Bytes::from_static(b"reverse"),
                    Bytes::from_static(b"locator"),
                    "4".repeat(40),
                    1,
                )
                .unwrap(),
            ],
            Vec::new(),
        )
        .unwrap()
    }

    struct MemorySource(Bytes);

    #[async_trait::async_trait]
    impl crab_storage::MultipartUploadSource for MemorySource {
        async fn byte_len(&self) -> crab_storage::Result<u64> {
            Ok(self.0.len() as u64)
        }

        async fn read_exact(&self, offset: u64, length: usize) -> crab_storage::Result<Bytes> {
            Ok(self.0.slice(offset as usize..offset as usize + length))
        }
    }

    #[tokio::test]
    async fn streamed_publication_stores_the_canonical_run_and_publishes_every_ref() {
        use crab_metadata::capsule_protocol::{
            DetachedGitPack, DetachedPackCapsule, StreamedLeafRun,
        };
        let store = Store::new(Arc::new(InMemory::new()));
        let router = StoreLayout::new(store, "repositories/streamed".to_owned());
        let base = initialize(&router, &"1".repeat(64), "refs/heads/main")
            .await
            .unwrap();
        let transaction = multi_ref_transaction(&base);
        let pack = Bytes::from(vec![7; 3 * 1024 * 1024]);
        let members = vec![vec![[4; 20]]];
        let expected = CapsuleRun::leaf_with_member_oids(
            Capsule::build(
                &transaction,
                vec![
                    CapsuleGitPack::new(
                        pack.clone(),
                        Bytes::from_static(b"index"),
                        Bytes::from_static(b"reverse"),
                        Bytes::from_static(b"locator"),
                        "4".repeat(40),
                        1,
                    )
                    .unwrap(),
                ],
                Vec::new(),
            )
            .unwrap(),
            members.clone(),
        )
        .unwrap();
        let prefix = DetachedPackCapsule::prefix(&transaction).unwrap();
        let mut hasher = blake3::Hasher::new();
        hasher.update(&prefix);
        hasher.update(&pack);
        let detached = DetachedPackCapsule::build(
            &transaction,
            DetachedGitPack {
                length: pack.len() as u64,
                blake3: blake3::hash(&pack).to_hex().to_string(),
                index: Bytes::from_static(b"index"),
                reverse_index: Bytes::from_static(b"reverse"),
                locator: Bytes::from_static(b"locator"),
                git_checksum: "4".repeat(40),
                object_count: 1,
            },
            Vec::new(),
            hasher,
        )
        .unwrap();
        let run = StreamedLeafRun::build(detached, members).unwrap();
        let mut wire = prefix.to_vec();
        wire.extend_from_slice(&pack);
        wire.extend_from_slice(run.suffix());
        let body = Arc::new(MemorySource(Bytes::from(wire)));
        let cancel = tokio_util::sync::CancellationToken::new();
        publish_streamed(&router, base, &transaction, &run, body.clone(), &cancel)
            .await
            .unwrap();
        let (stored, _) = router
            .store()
            .get_with_etag_bounded(&router.capsule_path(run.hash()), run.size())
            .await
            .unwrap();
        assert_eq!(stored, *expected.bytes());
        let root = open_root(&router).await.unwrap();
        for edit in transaction.edits() {
            let head = read_ref_head(&router, root.record().root(), edit.ref_name())
                .await
                .unwrap();
            assert_eq!(head.visible.oid(), edit.new_oid());
        }
        // A retried attempt finds the immutable run and only races on ref heads.
        let retry = publish_streamed(&router, root, &transaction, &run, body, &cancel).await;
        assert!(matches!(
            retry,
            Err(WriteError::RefChanged { .. } | WriteError::CorruptObject { .. })
        ));
    }

    #[tokio::test]
    async fn large_publication_keeps_the_async_runtime_available() {
        let store = Store::new(Arc::new(InMemory::new()));
        let router = StoreLayout::new(store, "repositories/responsive".to_owned());
        let base = initialize(&router, &"1".repeat(64), "refs/heads/main")
            .await
            .unwrap();
        let transaction = transaction(&base, None, &"2".repeat(40));
        let capsule = Capsule::build(
            &transaction,
            vec![
                CapsuleGitPack::new(
                    Bytes::from(vec![0; 16 * 1024 * 1024]),
                    Bytes::from_static(b"index"),
                    Bytes::from_static(b"reverse"),
                    Bytes::from_static(b"locator"),
                    "4".repeat(40),
                    1,
                )
                .unwrap(),
            ],
            Vec::new(),
        )
        .unwrap();
        let (started, ready) = tokio::sync::oneshot::channel();
        let publication = tokio::spawn(async move {
            started.send(()).unwrap();
            prepare_publication(&router, base, &transaction, capsule).await
        });
        ready.await.unwrap();
        // Lease-renewal tasks must run while a large leaf is encoded, even
        // when storage itself never suspends the publication future.
        assert!(!publication.is_finished());
        publication.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn clean_publication_uses_five_requests_including_epoch_confirmation() {
        let inner = Arc::new(InMemory::new());
        let seed_store = Store::new(inner.clone());
        let seed_router = StoreLayout::new(seed_store.clone(), "repositories/test".to_owned());
        initialize(&seed_router, &"1".repeat(64), "refs/heads/main")
            .await
            .unwrap();

        let observer = Arc::new(RecordingObserver::default());
        let store = Store::new(inner).with_storage_observer(observer.clone());
        let router = StoreLayout::new(store.clone(), "repositories/test".to_owned());
        let base = open_root(&router).await.unwrap();
        let transaction = transaction(&base, None, &"2".repeat(40));
        let capsule = capsule(&transaction);

        let published = publish(&router, base, &transaction, capsule).await.unwrap();

        assert_eq!(published.record().root().generation(), 0);
        let operations = observer
            .observations
            .lock()
            .unwrap()
            .iter()
            .filter(|observation| observation.outcome == StorageOutcome::Success)
            .map(|observation| observation.operation)
            .collect::<Vec<_>>();
        assert_eq!(
            operations,
            vec![
                StorageOperation::Get,
                StorageOperation::Put,
                StorageOperation::Get,
                StorageOperation::Put,
                StorageOperation::Get,
            ]
        );
    }

    #[tokio::test]
    async fn checksum_qualified_publication_uses_four_requests_including_epoch_confirmation() {
        let inner = Arc::new(InMemory::new());
        let seed_store = Store::new(inner.clone());
        let seed_router = StoreLayout::new(seed_store, "repositories/test".to_owned());
        initialize(&seed_router, &"1".repeat(64), "refs/heads/main")
            .await
            .unwrap();

        let observer = Arc::new(RecordingObserver::default());
        let store = Store::new(inner)
            .with_immutable_write_verification(ImmutableWriteVerification::Sha256Checksum)
            .with_storage_observer(observer.clone());
        let router = StoreLayout::new(store, "repositories/test".to_owned());
        let base = open_root(&router).await.unwrap();
        let transaction = transaction(&base, None, &"2".repeat(40));
        let capsule = capsule(&transaction);

        let published = publish(&router, base, &transaction, capsule).await.unwrap();

        assert_eq!(published.record().root().generation(), 0);
        let operations = observer
            .observations
            .lock()
            .unwrap()
            .iter()
            .filter(|observation| observation.outcome == StorageOutcome::Success)
            .map(|observation| observation.operation)
            .collect::<Vec<_>>();
        assert_eq!(
            operations,
            vec![
                StorageOperation::Get,
                StorageOperation::Put,
                StorageOperation::Put,
                StorageOperation::Get,
            ]
        );
    }

    #[tokio::test]
    async fn multi_ref_publication_commits_one_transaction_record() {
        let store = Store::new(Arc::new(InMemory::new()));
        let router = StoreLayout::new(store, "repositories/test".to_owned());
        initialize(&router, &"1".repeat(64), "refs/heads/main")
            .await
            .unwrap();
        let base = open_root(&router).await.unwrap();
        let transaction = multi_ref_transaction(&base);

        let published = publish(&router, base, &transaction, capsule(&transaction))
            .await
            .unwrap();

        let records = router
            .store()
            .list_prefix_bounded(&router.capsule_transactions_prefix(), 2)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(records.len(), 1);
        let (record, _) = router
            .store()
            .get_with_etag_bounded(
                &records[0].location,
                crab_metadata::capsule_protocol::MAX_CAPSULE_TRANSACTION_RECORD_BYTES,
            )
            .await
            .unwrap();
        let record =
            crab_metadata::capsule_protocol::CapsuleTransactionRecord::decode(&record).unwrap();
        assert_eq!(
            record.status(),
            crab_metadata::capsule_protocol::CapsuleTransactionStatus::Committed
        );
        for (ref_name, expected) in [
            ("refs/heads/main", "2".repeat(40)),
            ("refs/heads/feature", "3".repeat(40)),
        ] {
            let head = read_ref_head(&router, published.record().root(), ref_name)
                .await
                .unwrap();
            assert_eq!(head.visible.oid(), Some(expected.as_str()));
            assert_eq!(
                head.head.prepared_activation_id(),
                Some(record.activation_id())
            );
        }
    }

    #[tokio::test]
    async fn head_retarget_preserves_visible_per_ref_capsules() {
        let store = Store::new(Arc::new(InMemory::new()));
        let router = StoreLayout::new(store, "repositories/test".to_owned());
        let base = initialize(&router, &"1".repeat(64), "refs/heads/main")
            .await
            .unwrap();
        let transaction = multi_ref_transaction(&base);
        publish(&router, base.clone(), &transaction, capsule(&transaction))
            .await
            .unwrap();

        let retargeted = retarget_head(&router, base, "refs/heads/main", "refs/heads/feature")
            .await
            .unwrap();
        assert_eq!(retargeted.record().root().head(), "refs/heads/feature");
        for (ref_name, expected) in [
            ("refs/heads/main", "2".repeat(40)),
            ("refs/heads/feature", "3".repeat(40)),
        ] {
            let head = read_ref_head(&router, retargeted.record().root(), ref_name)
                .await
                .unwrap();
            assert_eq!(head.visible.oid(), Some(expected.as_str()));
        }
    }

    #[tokio::test]
    async fn planned_single_ref_uses_transaction_marker_and_repairs_its_receipt() {
        let store = Store::new(Arc::new(InMemory::new()));
        let router = StoreLayout::new(store, "repositories/test".to_owned());
        initialize(&router, &"1".repeat(64), "refs/heads/main")
            .await
            .unwrap();
        let base = open_root(&router).await.unwrap();
        let plan_id = "9".repeat(64);
        let transaction = CapsuleTransaction::for_plan(
            base.record().digest(),
            &plan_id,
            vec![CapsuleRefEdit::new(
                "refs/heads/main",
                None,
                Some("2".repeat(40)),
                None,
            )],
        )
        .unwrap();

        publish(&router, base, &transaction, capsule(&transaction))
            .await
            .unwrap();
        let receipt = crab_metadata::capsule_protocol::resolve_capsule_plan_receipt(
            router.store(),
            &router,
            &plan_id,
        )
        .await
        .unwrap()
        .unwrap();
        router
            .store()
            .delete(&router.capsule_plan_receipt_path(&plan_id))
            .await
            .unwrap();
        router
            .store()
            .delete(&router.capsule_committed_transaction_path(receipt.activation_id()))
            .await
            .unwrap();

        let repaired = crab_metadata::capsule_protocol::resolve_capsule_plan_receipt(
            router.store(),
            &router,
            &plan_id,
        )
        .await
        .unwrap()
        .unwrap();

        assert_eq!(receipt, repaired);
        assert_eq!(
            repaired.transaction().id().unwrap(),
            transaction.id().unwrap()
        );
        router
            .store()
            .get_with_etag_bounded(
                &router.capsule_committed_transaction_path(repaired.activation_id()),
                crab_metadata::capsule_protocol::MAX_CAPSULE_TRANSACTION_RECORD_BYTES,
            )
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn coordinated_publication_separates_immutable_prepare_from_visibility() {
        let store = Store::new(Arc::new(InMemory::new()));
        let router = StoreLayout::new(store, "repositories/test".to_owned());
        initialize(&router, &"1".repeat(64), "refs/heads/main")
            .await
            .unwrap();
        let base = open_root(&router).await.unwrap();
        let transaction = transaction(&base, None, &"2".repeat(40));
        let prepared = prepare_coordinated_publication(
            &router,
            base.clone(),
            &transaction,
            capsule(&transaction),
        )
        .await
        .unwrap();
        let descriptor = prepared.descriptor().clone();
        let rebuilt = coordinated_publication_descriptor(
            &descriptor.base_root_digest,
            &descriptor.transaction_id,
            &descriptor.run_hash,
            descriptor.run_size,
        );

        let before = read_ref_head(&router, base.record().root(), "refs/heads/main")
            .await
            .unwrap();
        assert_eq!(before.visible.oid(), None);
        assert_eq!(descriptor.transaction_id, transaction.id().unwrap());
        assert_eq!(descriptor.base_root_digest, base.record().digest());
        assert_eq!(rebuilt, descriptor);

        materialize_coordinated_publication(&router, prepared)
            .await
            .unwrap();

        let after = read_ref_head(&router, base.record().root(), "refs/heads/main")
            .await
            .unwrap();
        assert_eq!(
            after.visible.oid(),
            Some("2222222222222222222222222222222222222222")
        );
        let (record, _) = router
            .store()
            .get_with_etag_bounded(
                &router.capsule_transaction_path(&descriptor.activation_id),
                crab_metadata::capsule_protocol::MAX_CAPSULE_TRANSACTION_RECORD_BYTES,
            )
            .await
            .unwrap();
        assert_eq!(
            crab_metadata::capsule_protocol::CapsuleTransactionRecord::decode(&record)
                .unwrap()
                .status(),
            crab_metadata::capsule_protocol::CapsuleTransactionStatus::Committed
        );
    }

    #[tokio::test]
    async fn coordinated_repair_replays_verified_run_and_is_idempotent() {
        let source = StoreLayout::new(
            Store::new(Arc::new(InMemory::new())),
            "repositories/test".to_owned(),
        );
        let target = StoreLayout::new(
            Store::new(Arc::new(InMemory::new())),
            "repositories/test".to_owned(),
        );
        let source_base = initialize(&source, &"1".repeat(64), "refs/heads/main")
            .await
            .unwrap();
        let target_base = initialize(&target, &"1".repeat(64), "refs/heads/main")
            .await
            .unwrap();
        let transaction = transaction(&source_base, None, &"2".repeat(40));
        let prepared = prepare_coordinated_publication(
            &source,
            source_base,
            &transaction,
            capsule(&transaction),
        )
        .await
        .unwrap();
        let descriptor = prepared.descriptor().clone();
        let source_path = source.capsule_path(&descriptor.run_hash);
        let (run, _) = source
            .store()
            .get_with_etag_bounded(&source_path, descriptor.run_size)
            .await
            .unwrap();
        target
            .store()
            .put_if_absent_verified(&target.capsule_path(&descriptor.run_hash), run)
            .await
            .unwrap();

        materialize_coordinated_repair(&target, target_base.clone(), &descriptor, None)
            .await
            .unwrap();
        materialize_coordinated_repair(&target, target_base.clone(), &descriptor, None)
            .await
            .unwrap();

        let head = read_ref_head(&target, target_base.record().root(), "refs/heads/main")
            .await
            .unwrap();
        assert_eq!(
            head.visible.oid(),
            Some("2222222222222222222222222222222222222222")
        );
        assert_eq!(
            head.visible.transaction_id(),
            Some(descriptor.transaction_id.as_str())
        );
    }

    #[tokio::test]
    async fn coordinated_repair_rebuilds_batched_ref_compaction() {
        let source = StoreLayout::new(
            Store::new(Arc::new(InMemory::new())),
            "repositories/test".to_owned(),
        );
        let target = StoreLayout::new(
            Store::new(Arc::new(InMemory::new())),
            "repositories/test".to_owned(),
        );
        let source_base = initialize(&source, &"1".repeat(64), "refs/heads/main")
            .await
            .unwrap();
        let target_base = initialize(&target, &"1".repeat(64), "refs/heads/main")
            .await
            .unwrap();
        let mut previous = None;

        for sequence in 1..=32_u64 {
            let next = format!("{sequence:040x}");
            let transaction = transaction(&source_base, previous.as_deref(), &next);
            let prepared = prepare_coordinated_publication(
                &source,
                source_base.clone(),
                &transaction,
                capsule(&transaction),
            )
            .await
            .unwrap();
            let descriptor = prepared.descriptor().clone();
            let (leaf, _) = source
                .store()
                .get_with_etag_bounded(
                    &source.capsule_path(&descriptor.run_hash),
                    descriptor.run_size,
                )
                .await
                .unwrap();
            target
                .store()
                .put_if_absent_verified(&target.capsule_path(&descriptor.run_hash), leaf)
                .await
                .unwrap();
            materialize_coordinated_publication(&source, prepared)
                .await
                .unwrap();
            materialize_coordinated_repair(&target, target_base.clone(), &descriptor, None)
                .await
                .unwrap();
            previous = Some(next);
        }

        let source_head = read_ref_head(&source, source_base.record().root(), "refs/heads/main")
            .await
            .unwrap();
        let target_head = read_ref_head(&target, target_base.record().root(), "refs/heads/main")
            .await
            .unwrap();
        assert_eq!(source_head.visible, target_head.visible);
        assert_eq!(target_head.visible.frontier().len(), 1);
        assert_eq!(target_head.visible.frontier()[0].level(), 5);
    }

    #[tokio::test]
    async fn coordinated_repair_publishes_plan_receipt_for_fresh_activation() {
        let source = StoreLayout::new(
            Store::new(Arc::new(InMemory::new())),
            "repositories/test".to_owned(),
        );
        let target = StoreLayout::new(
            Store::new(Arc::new(InMemory::new())),
            "repositories/test".to_owned(),
        );
        let source_base = initialize(&source, &"1".repeat(64), "refs/heads/main")
            .await
            .unwrap();
        let target_base = initialize(&target, &"1".repeat(64), "refs/heads/main")
            .await
            .unwrap();
        let plan_id = "9".repeat(64);
        let planned_transaction = CapsuleTransaction::for_plan(
            source_base.record().digest(),
            &plan_id,
            vec![CapsuleRefEdit::new(
                "refs/heads/main",
                None,
                Some("2".repeat(40)),
                None,
            )],
        )
        .unwrap();
        let prepared = prepare_coordinated_publication(
            &source,
            source_base,
            &planned_transaction,
            capsule(&planned_transaction),
        )
        .await
        .unwrap();
        let descriptor = prepared.descriptor().clone();
        for path in [
            source.capsule_path(&descriptor.run_hash),
            source.capsule_plan_intent_path(&plan_id),
        ] {
            let (body, _) = source.store().get_with_etag(&path).await.unwrap();
            target
                .store()
                .put_if_absent_verified(&path, body)
                .await
                .unwrap();
        }
        let aborted = crab_metadata::capsule_protocol::CapsuleTransactionRecord::preparing(
            descriptor.activation_id.clone(),
            descriptor.transaction_id.clone(),
        )
        .unwrap()
        .abort()
        .unwrap();
        target
            .store()
            .create_strict(
                &target.capsule_transaction_path(&descriptor.activation_id),
                aborted.encode().unwrap(),
            )
            .await
            .unwrap();

        let repaired =
            materialize_coordinated_repair(&target, target_base.clone(), &descriptor, None)
                .await
                .unwrap();
        assert_ne!(repaired.activation_id(), descriptor.activation_id);
        let later = transaction(&target_base, Some(&"2".repeat(40)), &"3".repeat(40));
        publish(&target, target_base.clone(), &later, capsule(&later))
            .await
            .unwrap();
        let recovered = materialize_coordinated_repair(&target, target_base, &descriptor, None)
            .await
            .unwrap();
        assert_eq!(recovered.activation_id(), repaired.activation_id());
        let intent = crab_metadata::capsule_protocol::read_capsule_plan_intent(
            target.store(),
            &target,
            &plan_id,
        )
        .await
        .unwrap()
        .unwrap();
        let receipt = crab_metadata::capsule_protocol::publish_capsule_plan_repair_receipt(
            target.store(),
            &target,
            &intent,
            recovered.activation_id(),
        )
        .await
        .unwrap();

        assert_eq!(receipt.activation_id(), descriptor.activation_id);
        assert_eq!(receipt.committed_activation_id(), recovered.activation_id());
        assert_eq!(
            crab_metadata::capsule_protocol::resolve_capsule_plan_receipt(
                target.store(),
                &target,
                &plan_id,
            )
            .await
            .unwrap(),
            Some(receipt)
        );
    }

    #[tokio::test]
    async fn aborting_a_prepared_attempt_prevents_late_multi_ref_commit() {
        let store = Store::new(Arc::new(InMemory::new()));
        let router = StoreLayout::new(store, "repositories/test".to_owned());
        initialize(&router, &"1".repeat(64), "refs/heads/main")
            .await
            .unwrap();
        let base = open_root(&router).await.unwrap();
        let transaction = transaction(&base, None, &"2".repeat(40));
        let transaction_id = transaction.id().unwrap();
        let snapshot = read_ref_head(&router, base.record().root(), "refs/heads/main")
            .await
            .unwrap();
        let leaf = CapsuleRun::leaf(capsule(&transaction)).unwrap();
        let (prepared, _) = prepare_ref_successor(
            &router,
            snapshot,
            &transaction.edits()[0],
            &transaction_id,
            &run_pointer(&leaf).unwrap(),
            Some(&leaf),
            base.record().root().generation(),
        )
        .await
        .unwrap();
        let activation_id = "5".repeat(64);
        let record = crab_metadata::capsule_protocol::CapsuleTransactionRecord::preparing(
            activation_id.clone(),
            transaction_id.clone(),
        )
        .unwrap();
        let record_path = router.capsule_transaction_path(&activation_id);
        let record_etag = router
            .store()
            .create_strict_with_etag(&record_path, record.encode().unwrap())
            .await
            .unwrap();
        let state = prepared
            .candidate
            .visible(&std::collections::BTreeSet::new())
            .clone();
        let candidate = prepared
            .original
            .head
            .prepare(prepared.original.visible.clone(), activation_id, state)
            .unwrap();
        write_ref_head(&router, &prepared.original, &candidate)
            .await
            .unwrap();

        let visible = read_ref_head(&router, base.record().root(), "refs/heads/main")
            .await
            .unwrap();
        assert_eq!(visible.visible.oid(), None);
        let late_commit = router
            .store()
            .update(
                &record_path,
                record.commit().unwrap().encode().unwrap(),
                record_etag,
            )
            .await;
        assert!(matches!(
            late_commit,
            Err(StorageError::StateConflict { .. })
        ));
        let (stored, _) = router
            .store()
            .get_with_etag_bounded(
                &record_path,
                crab_metadata::capsule_protocol::MAX_CAPSULE_TRANSACTION_RECORD_BYTES,
            )
            .await
            .unwrap();
        assert_eq!(
            crab_metadata::capsule_protocol::CapsuleTransactionRecord::decode(&stored)
                .unwrap()
                .status(),
            crab_metadata::capsule_protocol::CapsuleTransactionStatus::Aborted
        );

        publish(&router, base, &transaction, capsule(&transaction))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn larger_runs_batch_at_thirty_two_and_retain_sources() {
        // Tiny inputs fold earlier; larger leaves exercise the normal batching tier.
        let capsule = |transaction: &CapsuleTransaction| {
            Capsule::build(
                transaction,
                Vec::new(),
                vec![crab_metadata::capsule_protocol::CapsuleSection::new(
                    crab_metadata::capsule_protocol::CapsuleSectionKind::FileData,
                    bytes::Bytes::from(vec![7; 512 * 1024]),
                )],
            )
            .unwrap()
        };
        let inner = Arc::new(InMemory::new());
        let observer = Arc::new(RecordingObserver::default());
        let store = Store::new(inner)
            .with_immutable_write_verification(ImmutableWriteVerification::Sha256Checksum)
            .with_storage_observer(observer.clone());
        let router = StoreLayout::new(store, "repositories/test".to_owned());
        initialize(&router, &"1".repeat(64), "refs/heads/main")
            .await
            .unwrap();
        let mut previous = None;
        let mut published = None;
        for sequence in 1..=31_u64 {
            let base = open_root(&router).await.unwrap();
            let next = format!("{sequence:040x}");
            let transaction = transaction(&base, previous.as_deref(), &next);
            published = Some(
                publish(&router, base, &transaction, capsule(&transaction))
                    .await
                    .unwrap(),
            );
            previous = Some(next);
        }

        let published = published.unwrap();
        let before = read_ref_head(&router, published.record().root(), "refs/heads/main")
            .await
            .unwrap();
        let prior_frontier = before.visible.frontier().to_vec();
        assert_eq!(prior_frontier.len(), 31);
        assert!(prior_frontier.iter().all(|pointer| pointer.level() == 0));

        let base = open_root(&router).await.unwrap();
        let next = format!("{:040x}", 32);
        let transaction = transaction(&base, previous.as_deref(), &next);
        observer.observations.lock().unwrap().clear();
        let published = publish(&router, base, &transaction, capsule(&transaction))
            .await
            .unwrap();
        let publication_operations = observer
            .observations
            .lock()
            .unwrap()
            .iter()
            .filter(|observation| observation.outcome == StorageOutcome::Success)
            .map(|observation| observation.operation)
            .collect::<Vec<_>>();
        assert_eq!(
            publication_operations
                .iter()
                .filter(|operation| **operation == StorageOperation::Get)
                .count(),
            33
        );
        assert_eq!(
            publication_operations
                .iter()
                .filter(|operation| **operation == StorageOperation::Put)
                .count(),
            // Source lifetime adds one immutable segment and its per-ref CAS
            // before the ref can stop exposing the original bodies to GC.
            5
        );

        let source_heads = router
            .store()
            .list_prefix(&router.capsule_source_heads_prefix())
            .await
            .unwrap()
            .into_iter()
            .map(|object| object.location)
            .collect::<Vec<_>>();
        let retained =
            crab_metadata::capsule_protocol::load_retained_capsule_sources(&router, &source_heads)
                .await
                .unwrap();
        let mut expected_sources = prior_frontier.clone();
        expected_sources.sort_by(|left, right| left.hash().cmp(right.hash()));
        assert_eq!(retained.runs(), expected_sources);

        let head = read_ref_head(&router, published.record().root(), "refs/heads/main")
            .await
            .unwrap();
        assert_eq!(head.visible.frontier().len(), 1);
        assert_eq!(head.visible.frontier()[0].level(), 5);
        let run =
            crab_metadata::capsule_protocol::load_capsule_run(&router, &head.visible.frontier()[0])
                .await
                .unwrap();
        assert_eq!(run.transaction_ids().len(), 32);
        for pointer in prior_frontier {
            let old_run = crab_metadata::capsule_protocol::load_capsule_run(&router, &pointer)
                .await
                .unwrap();
            assert_eq!(old_run.hash(), pointer.hash());
        }
    }

    #[tokio::test]
    async fn batched_ref_compaction_stays_below_ten_requests_per_push() {
        let inner = Arc::new(InMemory::new());
        let observer = Arc::new(RecordingObserver::default());
        let store = Store::new(inner)
            .with_immutable_write_verification(ImmutableWriteVerification::Sha256Checksum)
            .with_storage_observer(observer.clone());
        let router = StoreLayout::new(store, "repositories/test".to_owned());
        initialize(&router, &"1".repeat(64), "refs/heads/main")
            .await
            .unwrap();
        observer.observations.lock().unwrap().clear();

        let mut previous = None;
        let mut published = None;
        for sequence in 1..=65_u64 {
            let base = open_root(&router).await.unwrap();
            let next = format!("{sequence:040x}");
            let transaction = transaction(&base, previous.as_deref(), &next);
            published = Some(
                publish(&router, base, &transaction, capsule(&transaction))
                    .await
                    .unwrap(),
            );
            previous = Some(next);
        }

        let published = published.unwrap();
        assert_eq!(published.record().root().generation(), 0);
        let head = read_ref_head(&router, published.record().root(), "refs/heads/main")
            .await
            .unwrap();
        assert_eq!(
            head.visible
                .frontier()
                .iter()
                .map(CapsulePointer::level)
                .collect::<Vec<_>>(),
            vec![6, 0]
        );
        let request_count = observer
            .observations
            .lock()
            .unwrap()
            .iter()
            .filter(|observation| observation.outcome == StorageOutcome::Success)
            .count();
        assert!(request_count < 650, "request count was {request_count}");
        assert!((request_count as f64 / 65.0) < 10.0);
    }

    #[tokio::test]
    async fn five_hundred_pushes_roll_up_to_one_bounded_ref_run() {
        let observer = Arc::new(RecordingObserver::default());
        let store = Store::new(Arc::new(InMemory::new()))
            .with_immutable_write_verification(ImmutableWriteVerification::Sha256Checksum)
            .with_storage_observer(observer.clone());
        let router = StoreLayout::new(store, "repositories/test".to_owned());
        let mut base = initialize(&router, &"1".repeat(64), "refs/heads/main")
            .await
            .unwrap();
        let mut previous = None;
        let mut expected_transactions = Vec::with_capacity(1000);
        let mut total_requests = 0_usize;
        let mut first_run_hash = None;

        observer.observations.lock().unwrap().clear();
        for sequence in 1..=1000_u64 {
            let next = format!("{sequence:040x}");
            let transaction = transaction(&base, previous.as_deref(), &next);
            expected_transactions.push(transaction.id().unwrap().to_owned());
            observer.observations.lock().unwrap().clear();
            base = publish(&router, base, &transaction, capsule(&transaction))
                .await
                .unwrap();
            total_requests += observer
                .observations
                .lock()
                .unwrap()
                .iter()
                .filter(|observation| observation.outcome == StorageOutcome::Success)
                .count();
            previous = Some(next);
            if sequence == 500 {
                let head = read_ref_head(&router, base.record().root(), "refs/heads/main")
                    .await
                    .unwrap();
                assert_eq!(head.visible.oid(), previous.as_deref());
                assert_eq!(head.visible.frontier().len(), 1);
                let pointer = &head.visible.frontier()[0];
                assert_eq!(pointer.capsule_count(), 500);
                let run = crab_metadata::capsule_protocol::load_capsule_run(&router, pointer)
                    .await
                    .unwrap();
                assert_eq!(run.transaction_ids(), expected_transactions[..500]);
                first_run_hash = Some(pointer.hash().to_owned());
            }
        }

        let head = read_ref_head(&router, base.record().root(), "refs/heads/main")
            .await
            .unwrap();
        assert_eq!(head.visible.oid(), previous.as_deref());
        assert_eq!(head.visible.frontier().len(), 2);
        assert!(
            head.visible
                .frontier()
                .iter()
                .all(|pointer| pointer.capsule_count() == 500)
        );
        assert_eq!(
            head.visible.frontier()[0].hash(),
            first_run_hash.as_deref().unwrap()
        );
        for (pointer, expected) in head
            .visible
            .frontier()
            .iter()
            .zip(expected_transactions.chunks(500))
        {
            let run = crab_metadata::capsule_protocol::load_capsule_run(&router, pointer)
                .await
                .unwrap();
            assert_eq!(run.transaction_ids(), expected);
        }
        assert!((total_requests as f64 / 1000.0) < 10.0);
    }

    #[tokio::test]
    async fn checkpoint_may_split_a_compacted_ref_run() {
        let store = Store::new(Arc::new(InMemory::new()));
        let router = StoreLayout::new(store, "repositories/test".to_owned());
        let mut base = initialize(&router, &"1".repeat(64), "refs/heads/main")
            .await
            .unwrap();
        let mut previous = None;
        let mut checkpoint_transaction = None;
        let mut checkpoint_runs = None;

        for sequence in 1..=64_u64 {
            let next = format!("{sequence:040x}");
            let transaction = transaction(&base, previous.as_deref(), &next);
            base = publish(&router, base, &transaction, capsule(&transaction))
                .await
                .unwrap();
            previous = Some(next);
            if sequence == 40 {
                checkpoint_transaction = Some(transaction.id().unwrap());
                checkpoint_runs = Some(
                    read_ref_head(&router, base.record().root(), "refs/heads/main")
                        .await
                        .unwrap()
                        .visible
                        .frontier()
                        .to_vec(),
                );
            }
        }

        let checkpoint_transaction = checkpoint_transaction.unwrap();
        let checkpoint_runs = checkpoint_runs.unwrap();
        let mut sources = Vec::new();
        for pointer in &checkpoint_runs {
            let run = crab_metadata::capsule_protocol::load_capsule_run(&router, pointer)
                .await
                .unwrap();
            sources.push(
                crab_metadata::capsule_protocol::PackSourceDescriptor::from_capsule_run(&run)
                    .unwrap(),
            );
        }
        let checkpoint = LayeredCheckpoint::build(
            base.record().root().generation(),
            base.record().digest(),
            sources,
            crab_metadata::capsule_protocol::PointerCatalog::new(),
            None,
        )
        .unwrap();
        let checkpointed = publish_ref_layered_checkpoint(
            &router,
            base,
            &checkpoint,
            std::collections::BTreeMap::from([(
                "refs/heads/main".to_owned(),
                format!("{:040x}", 40),
            )]),
            std::collections::BTreeMap::new(),
            std::collections::BTreeMap::from([(
                "refs/heads/main".to_owned(),
                checkpoint_transaction.clone(),
            )]),
            checkpoint_runs,
        )
        .await
        .unwrap();
        let stored = crab_metadata::capsule_protocol::load_layered_checkpoint(
            &router,
            checkpointed.record().root().checkpoint().unwrap(),
            u64::MAX,
        )
        .await
        .unwrap();
        assert_eq!(stored.sources(), checkpoint.sources());

        let visible = read_ref_head(&router, checkpointed.record().root(), "refs/heads/main")
            .await
            .unwrap();
        assert_eq!(visible.visible.oid(), Some(format!("{:040x}", 64).as_str()));
        assert_eq!(
            visible.visible.checkpoint_transaction_id(),
            Some(checkpoint_transaction.as_str())
        );
        assert_eq!(visible.visible.frontier().len(), 1);
        assert_eq!(visible.visible.frontier()[0].level(), 6);
        let catalog =
            crab_metadata::capsule_protocol::load_pointer_catalog_from_root(&router, &checkpointed)
                .await
                .unwrap();
        assert!(catalog.files().is_empty());
    }

    #[tokio::test]
    async fn restore_epoch_makes_a_late_old_epoch_publication_invisible() {
        let store = Store::new(Arc::new(InMemory::new()));
        let router = StoreLayout::new(store, "repositories/test".to_owned());
        let base = initialize(&router, &"1".repeat(64), "refs/heads/main")
            .await
            .unwrap();
        let first = transaction(&base, None, &"2".repeat(40));
        let base = publish(&router, base, &first, capsule(&first))
            .await
            .unwrap();
        let visible = read_ref_head(&router, base.record().root(), "refs/heads/main")
            .await
            .unwrap();
        let run = crab_metadata::capsule_protocol::load_capsule_run(
            &router,
            &visible.visible.frontier()[0],
        )
        .await
        .unwrap();
        let source =
            crab_metadata::capsule_protocol::PackSourceDescriptor::from_capsule_run(&run).unwrap();
        let checkpoint = LayeredCheckpoint::build(
            base.record().root().generation(),
            base.record().digest(),
            vec![source],
            crab_metadata::capsule_protocol::PointerCatalog::new(),
            None,
        )
        .unwrap();
        let checkpointed = publish_ref_layered_checkpoint(
            &router,
            base,
            &checkpoint,
            std::collections::BTreeMap::from([("refs/heads/main".to_owned(), "2".repeat(40))]),
            std::collections::BTreeMap::new(),
            std::collections::BTreeMap::from([("refs/heads/main".to_owned(), first.id().unwrap())]),
            visible.visible.frontier().to_vec(),
        )
        .await
        .unwrap();
        // A push after a checkpoint carries a checkpoint-relative frontier;
        // retiring its epoch must hide both that frontier and its catalog delta.
        let late = transaction(&checkpointed, Some(&"2".repeat(40)), &"3".repeat(40));
        let prepared = prepare_publication(&router, checkpointed.clone(), &late, capsule(&late))
            .await
            .unwrap();
        let fenced = begin_restore(
            &router,
            checkpointed,
            crab_metadata::capsule_protocol::GcFence::new("f".repeat(64), 1).unwrap(),
            "e".repeat(64),
        )
        .await
        .unwrap();

        let error = publish_prepared(&router, prepared).await.unwrap_err();
        assert!(matches!(error, WriteError::CapsuleRefEpochChanged { .. }));
        let visible = read_ref_head(&router, fenced.record().root(), "refs/heads/main")
            .await
            .unwrap();
        let expected = "2".repeat(40);
        assert_eq!(visible.visible.oid(), Some(expected.as_str()));
        assert_eq!(visible.head.ref_epoch(), fenced.record().root().ref_epoch());

        let restored_oid = "4".repeat(40);
        let visibility_index = crab_metadata::git_visibility::GitVisibilityIndex::new(
            fenced.record().root().generation(),
            "6".repeat(64),
            "7".repeat(64),
            std::collections::BTreeMap::from([(
                "refs/heads/recovered".to_owned(),
                vec![restored_oid.clone()],
            )]),
        )
        .unwrap();
        let pack = CapsuleGitPack::new(
            Bytes::from_static(b"RESTORED PACK"),
            Bytes::from_static(b"restored index"),
            Bytes::from_static(b"restored reverse"),
            Bytes::from_static(b"restored locator"),
            "5".repeat(40),
            1,
        )
        .unwrap();
        let source = crab_metadata::capsule_protocol::PackLayer::build(&pack)
            .unwrap()
            .source_descriptor()
            .unwrap();
        let visibility = crab_metadata::capsule_protocol::LayeredVisibilitySnapshot::from_index(
            &visibility_index,
            &crab_metadata::capsule_protocol::source_catalog_digest(std::slice::from_ref(&source))
                .unwrap(),
        )
        .unwrap();
        let mut restored_catalog = crab_metadata::capsule_protocol::PointerCatalog::new();
        restored_catalog
            .insert_xorb(
                "8".repeat(64),
                crab_metadata::capsule_protocol::XorbCatalogEntry::new(
                    100,
                    "9".repeat(64),
                    vec![crab_metadata::capsule_protocol::XorbChunkEntry::new(
                        "a".repeat(64),
                        9,
                    )],
                ),
            )
            .unwrap();
        restored_catalog
            .insert_shard(
                "b".repeat(64),
                crab_metadata::capsule_protocol::ShardCatalogEntry::new(50, vec!["8".repeat(64)]),
            )
            .unwrap();
        restored_catalog
            .insert_file(
                "c".repeat(64),
                crab_metadata::capsule_protocol::FileCatalogEntry::new(9, "b".repeat(64)),
            )
            .unwrap();
        let restore_checkpoint_body = LayeredCheckpoint::build(
            fenced.record().root().generation(),
            fenced.record().digest(),
            vec![source],
            restored_catalog.clone(),
            Some(visibility),
        )
        .unwrap();
        let restored = restore_checkpoint(
            &router,
            fenced.clone(),
            &restore_checkpoint_body,
            std::collections::BTreeMap::from([("refs/heads/recovered".to_owned(), restored_oid)]),
            std::collections::BTreeMap::new(),
            "refs/heads/recovered".to_owned(),
        )
        .await
        .unwrap();
        assert_eq!(
            restored.record().root().checkpoint(),
            Some(&restore_checkpoint_body.pointer().unwrap())
        );
        assert_eq!(
            restored.record().root().generation(),
            fenced.record().root().generation() + 1
        );
        assert_eq!(
            restored.record().root().ref_epoch(),
            fenced.record().root().ref_epoch()
        );
        assert_eq!(restored.record().root().head(), "refs/heads/recovered");
        assert_eq!(
            restored.record().root().history(),
            fenced.record().root().history()
        );
        let released = end_gc(&router, restored, &"f".repeat(64)).await.unwrap();
        assert!(released.record().root().gc_fence().is_none());
        assert_eq!(
            crab_metadata::capsule_protocol::load_pointer_catalog_from_root(&router, &released)
                .await
                .unwrap(),
            restored_catalog
        );
        let next = transaction(&released, None, &"d".repeat(40));
        publish(&router, released, &next, capsule(&next))
            .await
            .unwrap();
        assert_eq!(
            crab_metadata::capsule_protocol::load_pointer_catalog(&router)
                .await
                .unwrap(),
            restored_catalog
        );
    }

    #[tokio::test]
    async fn checkpoint_retains_compacted_capsules_in_one_history_put() {
        let observer = Arc::new(RecordingObserver::default());
        let store = Store::new(Arc::new(InMemory::new()))
            .with_immutable_write_verification(ImmutableWriteVerification::Sha256Checksum)
            .with_storage_observer(observer.clone());
        let router = StoreLayout::new(store, "repositories/test".to_owned());
        let base = initialize(&router, &"1".repeat(64), "refs/heads/main")
            .await
            .unwrap();
        let first_transaction = transaction(&base, None, &"2".repeat(40));
        let transaction_id = first_transaction.id().unwrap();
        let base = publish(
            &router,
            base,
            &first_transaction,
            capsule(&first_transaction),
        )
        .await
        .unwrap();
        let head = read_ref_head(&router, base.record().root(), "refs/heads/main")
            .await
            .unwrap();
        let runs = head.visible.frontier().to_vec();
        let refs =
            std::collections::BTreeMap::from([("refs/heads/main".to_owned(), "2".repeat(40))]);
        let positions =
            std::collections::BTreeMap::from([("refs/heads/main".to_owned(), transaction_id)]);
        let run = crab_metadata::capsule_protocol::load_capsule_run(&router, &runs[0])
            .await
            .unwrap();
        let source =
            crab_metadata::capsule_protocol::PackSourceDescriptor::from_capsule_run(&run).unwrap();
        let checkpoint = LayeredCheckpoint::build(
            base.record().root().generation(),
            base.record().digest(),
            vec![source],
            crab_metadata::capsule_protocol::PointerCatalog::new(),
            None,
        )
        .unwrap();
        observer.observations.lock().unwrap().clear();

        let published = publish_ref_layered_checkpoint(
            &router,
            base,
            &checkpoint,
            refs.clone(),
            std::collections::BTreeMap::new(),
            positions.clone(),
            runs.clone(),
        )
        .await
        .unwrap();

        let history = published.record().root().history().unwrap();
        let segments =
            crab_metadata::capsule_protocol::load_history_chain(&router, history, 8, 1024 * 1024)
                .await
                .unwrap();
        assert_eq!(segments.len(), 1);
        assert_eq!(segments[0].refs(), &refs);
        assert_eq!(segments[0].compacted_ref_transactions(), &positions);
        assert_eq!(segments[0].capsule_runs(), runs);
        let stored = crab_metadata::capsule_protocol::load_layered_checkpoint(
            &router,
            segments[0].checkpoint(),
            u64::MAX,
        )
        .await
        .unwrap();
        assert_eq!(stored.sources(), checkpoint.sources());
        let puts = observer
            .observations
            .lock()
            .unwrap()
            .iter()
            .filter(|observation| {
                observation.outcome == StorageOutcome::Success
                    && observation.operation == StorageOperation::Put
            })
            .count();
        assert_eq!(puts, 3, "checkpoint, history, and root are the only writes");

        let second = transaction(&published, Some(&"2".repeat(40)), &"4".repeat(40));
        let second_id = second.id().unwrap();
        let base = publish(&router, published, &second, capsule(&second))
            .await
            .unwrap();
        let head = read_ref_head(&router, base.record().root(), "refs/heads/main")
            .await
            .unwrap();
        let run =
            crab_metadata::capsule_protocol::load_capsule_run(&router, &head.visible.frontier()[0])
                .await
                .unwrap();
        let mut sources = checkpoint.sources().to_vec();
        sources.push(
            crab_metadata::capsule_protocol::PackSourceDescriptor::from_capsule_run(&run).unwrap(),
        );
        let checkpoint = LayeredCheckpoint::build(
            base.record().root().generation(),
            base.record().digest(),
            sources,
            crab_metadata::capsule_protocol::PointerCatalog::new(),
            None,
        )
        .unwrap();
        let published = publish_ref_layered_checkpoint(
            &router,
            base,
            &checkpoint,
            std::collections::BTreeMap::from([("refs/heads/main".to_owned(), "4".repeat(40))]),
            std::collections::BTreeMap::new(),
            std::collections::BTreeMap::from([("refs/heads/main".to_owned(), second_id)]),
            head.visible.frontier().to_vec(),
        )
        .await
        .unwrap();
        let history = published.record().root().history().unwrap();
        let segments =
            crab_metadata::capsule_protocol::load_history_chain(&router, history, 8, 1024 * 1024)
                .await
                .unwrap();

        assert_eq!(segments.len(), 2);
        assert_eq!(segments[0].checkpoint().covered_generation(), 1);
        assert_eq!(segments[1].checkpoint().covered_generation(), 0);
        assert_eq!(segments[0].previous().unwrap().hash(), segments[1].hash());
        let stored = crab_metadata::capsule_protocol::load_layered_checkpoint(
            &router,
            segments[0].checkpoint(),
            u64::MAX,
        )
        .await
        .unwrap();
        assert_eq!(stored.sources(), checkpoint.sources());

        let newest = &segments[0];
        let replacement = HistorySegment::build(
            newest.checkpoint().clone(),
            None,
            HistorySegmentState::new(
                newest.refs().clone(),
                newest.peeled_refs().clone(),
                newest.head().to_owned(),
                newest.compacted_ref_transactions().clone(),
                newest.capsule_runs().to_vec(),
            ),
        )
        .unwrap();
        let fence_id = "f".repeat(64);
        let fenced = begin_gc(
            &router,
            published,
            crab_metadata::capsule_protocol::GcFence::new(&fence_id, 1).unwrap(),
        )
        .await
        .unwrap();
        let replaced = replace_history(&router, fenced, &[replacement])
            .await
            .unwrap();
        let released = end_gc(&router, replaced, &fence_id).await.unwrap();
        let retained = crab_metadata::capsule_protocol::load_history_chain(
            &router,
            released.record().root().history().unwrap(),
            8,
            1024 * 1024,
        )
        .await
        .unwrap();

        assert_eq!(retained.len(), 1);
        assert_eq!(
            retained[0].checkpoint(),
            released.record().root().checkpoint().unwrap()
        );
        assert!(released.record().root().gc_fence().is_none());
    }

    #[tokio::test]
    async fn stale_same_ref_cannot_publish_over_a_winner() {
        let store = Store::new(Arc::new(InMemory::new()));
        let router = StoreLayout::new(store.clone(), "repositories/test".to_owned());
        initialize(&router, &"1".repeat(64), "refs/heads/main")
            .await
            .unwrap();
        let first_base = open_root(&router).await.unwrap();
        let stale_base = open_root(&router).await.unwrap();
        let first_transaction = transaction(&first_base, None, &"2".repeat(40));
        publish(
            &router,
            first_base,
            &first_transaction,
            capsule(&first_transaction),
        )
        .await
        .unwrap();
        let stale_transaction = transaction(&stale_base, None, &"3".repeat(40));

        let error = publish(
            &router,
            stale_base.clone(),
            &stale_transaction,
            capsule(&stale_transaction),
        )
        .await
        .expect_err("stale ref-head CAS must fail");

        assert!(matches!(error, WriteError::RefChanged { .. }));
        let visible = read_ref_head(&router, stale_base.record().root(), "refs/heads/main")
            .await
            .unwrap();
        assert_eq!(
            visible.visible.oid(),
            Some("2222222222222222222222222222222222222222")
        );
    }

    #[tokio::test]
    async fn source_retention_conflict_retries_before_ref_visibility() {
        let inner = Arc::new(InMemory::new());
        let seed = StoreLayout::new(Store::new(inner.clone()), "repositories/test".to_owned());
        let mut base = initialize(&seed, &"1".repeat(64), "refs/heads/main")
            .await
            .unwrap();
        let mut previous = None;
        for sequence in 1..=3 {
            let next = format!("{sequence:040x}");
            let edit = transaction(&base, previous.as_deref(), &next);
            base = publish(&seed, base, &edit, capsule(&edit)).await.unwrap();
            previous = Some(next);
        }
        let fault = Arc::new(LostHeadReplyStore {
            inner,
            head_path: seed
                .capsule_source_head_path(&blake3::hash(b"refs/heads/main").to_hex())
                .to_string(),
            lost: AtomicBool::new(false),
            reject: AtomicBool::new(false),
            reject_once: AtomicBool::new(false),
        });
        let router = StoreLayout::new(
            Store::with_retry(
                fault.clone(),
                crab_storage::RetryPolicy {
                    max_attempts: 2,
                    base: std::time::Duration::ZERO,
                    cap: std::time::Duration::ZERO,
                },
            ),
            seed.repo_prefix().to_owned(),
        );
        let edit = transaction(&base, previous.as_deref(), &format!("{:040x}", 4));
        let error = publish(&router, base.clone(), &edit, capsule(&edit))
            .await
            .expect_err("lost source-head creation reply must stop preparation");
        assert!(fault.lost.load(Ordering::Acquire));
        assert!(matches!(error, WriteError::RefChanged { .. }), "{error:?}");
        let visible = read_ref_head(&router, base.record().root(), "refs/heads/main")
            .await
            .unwrap();
        assert_eq!(visible.visible.oid(), previous.as_deref());
        let published = publish(&router, base, &edit, capsule(&edit)).await.unwrap();
        let visible = read_ref_head(&router, published.record().root(), "refs/heads/main")
            .await
            .unwrap();
        assert_eq!(visible.visible.oid(), Some(format!("{:040x}", 4).as_str()));
    }

    #[tokio::test]
    async fn conflicting_immutable_retention_bytes_remain_terminal() {
        let store = Store::with_retry(
            Arc::new(InMemory::new()),
            crab_storage::RetryPolicy {
                max_attempts: 1,
                base: std::time::Duration::ZERO,
                cap: std::time::Duration::ZERO,
            },
        );
        let router = StoreLayout::new(store, "repositories/test".to_owned());
        let mut base = initialize(&router, &"1".repeat(64), "refs/heads/main")
            .await
            .unwrap();
        let mut previous = None;
        for sequence in 1..=3 {
            let next = format!("{sequence:040x}");
            let edit = transaction(&base, previous.as_deref(), &next);
            base = publish(&router, base, &edit, capsule(&edit)).await.unwrap();
            previous = Some(next);
        }
        let edit = transaction(&base, previous.as_deref(), &format!("{:040x}", 4));
        let body = capsule(&edit);
        let prepared = prepare_publication(&router, base.clone(), &edit, body.clone())
            .await
            .unwrap();
        drop(prepared);
        let head_path = router.capsule_source_head_path(&blake3::hash(b"refs/heads/main").to_hex());
        let retained = crab_metadata::capsule_protocol::load_retained_capsule_sources(
            &router,
            std::slice::from_ref(&head_path),
        )
        .await
        .unwrap();
        let segment_path = retained
            .paths()
            .iter()
            .find(|path| {
                path.filename()
                    .is_some_and(|hash| router.capsule_source_segment_path(hash) == **path)
            })
            .unwrap()
            .clone();
        // Replay the same preparation against an occupied immutable key, while
        // leaving ref visibility and the independently stored segment identity intact.
        router.store().delete(&head_path).await.unwrap();
        router
            .store()
            .put_overwrite(&segment_path, Bytes::from_static(b"conflicting bytes"))
            .await
            .unwrap();
        let error = prepare_publication(&router, base, &edit, body)
            .await
            .unwrap_err();
        assert!(matches!(
            error,
            WriteError::Metadata(crab_metadata::error::MetadataError::Storage {
                source: StorageError::StateConflict { path },
            }) if path == segment_path.as_ref()
        ));
    }

    #[tokio::test]
    async fn captured_ref_head_cas_rejects_a_same_ref_winner() {
        let store = Store::new(Arc::new(InMemory::new()));
        let router = StoreLayout::new(store, "repositories/test".to_owned());
        let mut base = initialize(&router, &"1".repeat(64), "refs/heads/main")
            .await
            .unwrap();
        let seed = transaction(&base, None, &"2".repeat(40));
        base = publish(&router, base, &seed, capsule(&seed)).await.unwrap();

        let stale_base = base.clone();
        let captured = read_ref_head(&router, base.record().root(), "refs/heads/main")
            .await
            .unwrap();
        let ref_head_bases = std::collections::BTreeMap::from([(
            "refs/heads/main".to_owned(),
            Some((
                captured.head.encode().unwrap(),
                captured.etag.clone().unwrap(),
            )),
        )]);

        let winner = transaction(&base, Some(&"2".repeat(40)), &"3".repeat(40));
        base = publish(&router, base, &winner, capsule(&winner))
            .await
            .unwrap();
        let late = transaction(&stale_base, Some(&"2".repeat(40)), &"4".repeat(40));
        let error = publish_with_ref_head_bases(
            &router,
            stale_base,
            &late,
            capsule(&late),
            &ref_head_bases,
        )
        .await
        .expect_err("stale captured ETag must fail its ref-head CAS");

        assert!(matches!(error, WriteError::RefChanged { .. }));
        let visible = read_ref_head(&router, base.record().root(), "refs/heads/main")
            .await
            .unwrap();
        assert_eq!(visible.visible.oid(), Some("3".repeat(40).as_str()));
    }

    #[tokio::test]
    async fn catalog_write_failure_cannot_publish_checkpoint_or_restore() {
        use crab_metadata::capsule_protocol::{
            FileCatalogEntry, GcFence, LayeredVisibilitySnapshot, PointerCatalog,
            ShardCatalogEntry, source_catalog_digest,
        };
        for restore in [false, true] {
            let inner = Arc::new(InMemory::new());
            let seed = StoreLayout::new(
                Store::new(inner.clone()),
                "repositories/catalog-barrier".to_owned(),
            );
            let mut base = initialize(&seed, &"1".repeat(64), "refs/heads/main")
                .await
                .unwrap();
            let transaction = transaction(&base, None, &"2".repeat(40));
            let run = CapsuleRun::leaf(capsule(&transaction)).unwrap();
            let source =
                crab_metadata::capsule_protocol::PackSourceDescriptor::from_capsule_run(&run)
                    .unwrap();
            seed.store()
                .put_if_absent_verified(&seed.capsule_path(run.hash()), run.bytes().clone())
                .await
                .unwrap();
            // Generation zero forbids checkpoint state. Establish a valid
            // generation before testing replacement and restore barriers.
            let initial = LayeredCheckpoint::build(
                0,
                base.record().digest(),
                vec![source.clone()],
                PointerCatalog::new(),
                None,
            )
            .unwrap();
            base = publish_ref_layered_checkpoint(
                &seed,
                base,
                &initial,
                Default::default(),
                Default::default(),
                Default::default(),
                Vec::new(),
            )
            .await
            .unwrap();
            if restore {
                base = begin_gc(&seed, base, GcFence::new("e".repeat(64), u64::MAX).unwrap())
                    .await
                    .unwrap();
            }
            let visibility = crab_metadata::git_visibility::GitVisibilityIndex::new(
                0,
                "a".repeat(64),
                "b".repeat(64),
                Default::default(),
            )
            .unwrap();
            let visibility = LayeredVisibilitySnapshot::from_index(
                &visibility,
                &source_catalog_digest(std::slice::from_ref(&source)).unwrap(),
            )
            .unwrap();
            let mut catalog = PointerCatalog::new();
            catalog
                .insert_shard("a".repeat(64), ShardCatalogEntry::new(1, Vec::new()))
                .unwrap();
            catalog
                .insert_file("b".repeat(64), FileCatalogEntry::new(1, "a".repeat(64)))
                .unwrap();
            let checkpoint = LayeredCheckpoint::build(
                base.record().root().generation(),
                base.record().digest(),
                vec![source],
                catalog.clone(),
                Some(visibility),
            )
            .unwrap();
            let fault = Arc::new(LostHeadReplyStore {
                inner,
                head_path: seed
                    .capsule_catalog_path(checkpoint.catalog().unwrap().hash())
                    .to_string(),
                lost: AtomicBool::new(true),
                reject: AtomicBool::new(true),
                reject_once: AtomicBool::new(false),
            });
            let router = StoreLayout::new(
                Store::with_retry(
                    fault.clone(),
                    crab_storage::RetryPolicy {
                        max_attempts: 1,
                        base: std::time::Duration::ZERO,
                        cap: std::time::Duration::ZERO,
                    },
                ),
                seed.repo_prefix().to_owned(),
            );
            let publish = |base| async {
                if restore {
                    restore_checkpoint(
                        &router,
                        base,
                        &checkpoint,
                        Default::default(),
                        Default::default(),
                        "refs/heads/main".to_owned(),
                    )
                    .await
                } else {
                    publish_layered_checkpoint(&router, base, &checkpoint).await
                }
            };
            assert!(publish(base.clone()).await.is_err(), "restore={restore}");
            assert_eq!(
                open_root(&seed).await.unwrap().record().digest(),
                base.record().digest()
            );
            assert!(matches!(
                seed.store()
                    .head(&seed.capsule_checkpoint_path(checkpoint.hash()))
                    .await,
                Err(StorageError::NotFound { .. })
            ));
            fault.reject.store(false, Ordering::Release);
            let published = publish(base).await.unwrap();
            let loaded = crab_metadata::capsule_protocol::load_layered_checkpoint(
                &seed,
                published.record().root().checkpoint().unwrap(),
                u64::MAX,
            )
            .await
            .unwrap();
            assert_eq!(
                loaded
                    .pointer_catalog_from_store(&seed, u64::MAX)
                    .await
                    .unwrap(),
                catalog
            );
        }
    }

    #[tokio::test]
    async fn transient_head_failure_recovers_after_unchanged_readback() {
        for seed_count in [0, 1, 31] {
            for multiple in [false, true] {
                let inner = Arc::new(InMemory::new());
                let seed =
                    StoreLayout::new(Store::new(inner.clone()), "repositories/test".to_owned());
                let mut base = initialize(&seed, &"1".repeat(64), "refs/heads/main")
                    .await
                    .unwrap();
                for sequence in 1..=seed_count {
                    let old = (sequence > 1).then(|| format!("{:040x}", sequence - 1));
                    let first = transaction(&base, old.as_deref(), &format!("{sequence:040x}"));
                    base = publish(&seed, base, &first, capsule(&first)).await.unwrap();
                }
                let fault = Arc::new(LostHeadReplyStore {
                    inner,
                    head_path: seed
                        .capsule_ref_head_path(
                            &crab_metadata::capsule_protocol::capsule_ref_name_key(
                                "refs/heads/main",
                            ),
                        )
                        .to_string(),
                    lost: AtomicBool::new(true),
                    reject: AtomicBool::new(false),
                    reject_once: AtomicBool::new(true),
                });
                let router = StoreLayout::new(
                    Store::with_retry(
                        fault,
                        crab_storage::RetryPolicy {
                            max_attempts: 1,
                            base: std::time::Duration::ZERO,
                            cap: std::time::Duration::ZERO,
                        },
                    ),
                    "repositories/test".to_owned(),
                );
                let mut edits = vec![CapsuleRefEdit::new(
                    "refs/heads/main",
                    (seed_count > 0).then(|| format!("{seed_count:040x}")),
                    Some(format!("{:040x}", seed_count + 1)),
                    None,
                )];
                if multiple {
                    edits.push(CapsuleRefEdit::new(
                        "refs/heads/feature",
                        None,
                        Some("4".repeat(40)),
                        None,
                    ));
                }
                let transaction = CapsuleTransaction::new(base.record().digest(), edits).unwrap();
                let root = publish(&router, base, &transaction, capsule(&transaction))
                    .await
                    .unwrap();
                let head = read_ref_head(&router, root.record().root(), "refs/heads/main")
                    .await
                    .unwrap();
                assert_eq!(
                    head.visible.transaction_id(),
                    Some(transaction.id().unwrap().as_str())
                );
            }
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "requires an isolated real S3 bucket; retains metadata proof"]
    async fn live_s3_ref_head_failure_recovers_after_unchanged_readback() {
        let bucket = std::env::var("CRAB_TEST_BUCKET").unwrap();
        let store =
            crab_storage::build_static_env_store(&bucket, crab_storage::StorageProviderKind::S3)
                .unwrap();
        for multiple in [false, true] {
            let prefix = format!("transport-probe/ref-cas-recovery-{}", uuid::Uuid::now_v7());
            let seed = StoreLayout::new(store.clone(), prefix.clone());
            let base = initialize(&seed, &"1".repeat(64), "refs/heads/main")
                .await
                .unwrap();
            let first = transaction(&base, None, &"2".repeat(40));
            let base = publish(&seed, base, &first, capsule(&first)).await.unwrap();
            let fault = Arc::new(LostHeadReplyStore {
                inner: Arc::clone(store.inner()),
                head_path: seed
                    .capsule_ref_head_path(&crab_metadata::capsule_protocol::capsule_ref_name_key(
                        "refs/heads/main",
                    ))
                    .to_string(),
                lost: AtomicBool::new(true),
                reject: AtomicBool::new(false),
                reject_once: AtomicBool::new(true),
            });
            let router = StoreLayout::new(Store::new(fault), prefix.clone());
            let mut edits = vec![CapsuleRefEdit::new(
                "refs/heads/main",
                Some("2".repeat(40)),
                Some("3".repeat(40)),
                None,
            )];
            if multiple {
                edits.push(CapsuleRefEdit::new(
                    "refs/heads/feature",
                    None,
                    Some("4".repeat(40)),
                    None,
                ));
            }
            let transaction = CapsuleTransaction::new(base.record().digest(), edits).unwrap();
            let started = Instant::now();
            let root = publish(&router, base, &transaction, capsule(&transaction))
                .await
                .unwrap();
            for edit in transaction.edits() {
                let head = read_ref_head(&router, root.record().root(), edit.ref_name())
                    .await
                    .unwrap();
                assert_eq!(
                    head.visible.transaction_id(),
                    Some(transaction.id().unwrap().as_str())
                );
            }
            println!(
                r#"{{"prefix":"{prefix}","multiple_refs":{multiple},"recovered":true,"elapsed_s":{}}}"#,
                started.elapsed().as_secs_f64()
            );
        }
    }

    async fn legacy_upgrade_root(store: Store) -> (StoreLayout<Store>, RootSnapshot) {
        let layout = StoreLayout::new(store, "repositories/format-upgrade".to_owned());
        layout
            .store()
            .put_overwrite(
                &layout.capsule_root_path(),
                Bytes::from_static(include_bytes!(
                    "../../crab-metadata/tests/fixtures/capsule-v1/root.bin"
                )),
            )
            .await
            .unwrap();
        let base = open_root(&layout).await.unwrap();
        (layout, base)
    }

    #[tokio::test]
    async fn format_upgrade_unborn_rotates_epoch_without_changing_repository_identity() {
        let (layout, before) = legacy_upgrade_root(Store::new(Arc::new(InMemory::new()))).await;
        let after = upgrade_unborn(&layout, before.clone(), "a".repeat(64))
            .await
            .unwrap();
        assert_eq!(after.record().root().format(), 2);
        assert_eq!(
            after.record().root().repository_id(),
            before.record().root().repository_id()
        );
        assert_eq!(after.record().root().ref_epoch(), "a".repeat(64));
        assert_eq!(
            after.record().root().parent_root_digest(),
            Some(before.record().digest())
        );
    }

    #[tokio::test]
    async fn format_upgrade_ordinary_and_coordinated_writes_refuse_legacy_before_storage_effects() {
        let observer = Arc::new(RecordingObserver::default());
        let store = Store::new(Arc::new(InMemory::new())).with_storage_observer(observer.clone());
        let (layout, base) = legacy_upgrade_root(store).await;
        observer.observations.lock().unwrap().clear();
        let transaction = transaction(&base, None, &"2".repeat(40));
        let direct = prepare_publication_with_ref_head_bases(
            &layout,
            base.clone(),
            &transaction,
            capsule(&transaction),
            &std::collections::BTreeMap::new(),
        )
        .await;
        assert!(matches!(
            direct,
            Err(WriteError::Metadata(
                crab_metadata::error::MetadataError::RepositoryFormatUpgradeRequired {
                    found: 1,
                    supported: 2
                }
            ))
        ));
        let descriptor = coordinated_publication_descriptor(
            base.record().digest(),
            &"3".repeat(64),
            &"4".repeat(64),
            100,
        );
        let repair = materialize_coordinated_repair(&layout, base, &descriptor, None).await;
        assert!(matches!(
            repair,
            Err(WriteError::Metadata(
                crab_metadata::error::MetadataError::RepositoryFormatUpgradeRequired {
                    found: 1,
                    supported: 2
                }
            ))
        ));
        assert!(observer.observations.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn format_upgrade_recovers_lost_root_cas_reply() {
        let inner = Arc::new(InMemory::new());
        let (seed, _) = legacy_upgrade_root(Store::new(inner.clone())).await;
        let fault = Arc::new(LostHeadReplyStore {
            inner,
            head_path: seed.capsule_root_path().to_string(),
            lost: AtomicBool::new(false),
            reject: AtomicBool::new(false),
            reject_once: AtomicBool::new(false),
        });
        let store = Store::with_retry(
            fault.clone(),
            crab_storage::RetryPolicy {
                max_attempts: 1,
                base: std::time::Duration::ZERO,
                cap: std::time::Duration::ZERO,
            },
        );
        let layout = StoreLayout::new(store, seed.repo_prefix().to_owned());
        let before = open_root(&layout).await.unwrap();
        let after = upgrade_unborn(&layout, before, "a".repeat(64))
            .await
            .unwrap();
        assert!(fault.lost.load(Ordering::Acquire));
        assert_eq!(after.record().root().format(), 2);
        assert_eq!(
            open_root(&layout).await.unwrap().record().digest(),
            after.record().digest()
        );
    }

    #[tokio::test]
    async fn format_upgrade_retries_an_interrupted_root_cas_without_replacing_source_state() {
        let inner = Arc::new(InMemory::new());
        let (seed, _) = legacy_upgrade_root(Store::new(inner.clone())).await;
        let fault = Arc::new(LostHeadReplyStore {
            inner,
            head_path: seed.capsule_root_path().to_string(),
            lost: AtomicBool::new(true),
            reject: AtomicBool::new(false),
            reject_once: AtomicBool::new(true),
        });
        let store = Store::with_retry(
            fault,
            crab_storage::RetryPolicy {
                max_attempts: 1,
                base: std::time::Duration::ZERO,
                cap: std::time::Duration::ZERO,
            },
        );
        let layout = StoreLayout::new(store, seed.repo_prefix().to_owned());
        let before = open_root(&layout).await.unwrap();
        assert!(
            upgrade_unborn(&layout, before.clone(), "a".repeat(64))
                .await
                .is_err()
        );
        assert_eq!(
            open_root(&layout).await.unwrap().record().digest(),
            before.record().digest()
        );
        let after = upgrade_unborn(&layout, before.clone(), "a".repeat(64))
            .await
            .unwrap();
        assert_eq!(after.record().root().format(), 2);
        let stale = transaction(&before, None, &"2".repeat(40));
        assert!(
            publish(&layout, before, &stale, capsule(&stale))
                .await
                .is_err()
        );
        assert_eq!(
            open_root(&layout).await.unwrap().record().digest(),
            after.record().digest()
        );
    }

    #[tokio::test]
    async fn lost_ref_head_update_reply_reconciles_as_committed_success() {
        let inner = Arc::new(InMemory::new());
        let seed_store = Store::new(inner.clone());
        let seed_router = StoreLayout::new(seed_store.clone(), "repositories/test".to_owned());
        initialize(&seed_router, &"1".repeat(64), "refs/heads/main")
            .await
            .unwrap();
        let fault_store = Store::with_retry(
            Arc::new(LostHeadReplyStore {
                inner,
                head_path: seed_router
                    .capsule_ref_head_path(&crab_metadata::capsule_protocol::capsule_ref_name_key(
                        "refs/heads/main",
                    ))
                    .to_string(),
                lost: AtomicBool::new(false),
                reject: AtomicBool::new(false),
                reject_once: AtomicBool::new(false),
            }),
            crab_storage::RetryPolicy {
                max_attempts: 1,
                base: std::time::Duration::ZERO,
                cap: std::time::Duration::ZERO,
            },
        );
        let router = StoreLayout::new(fault_store.clone(), "repositories/test".to_owned());
        let base = open_root(&router).await.unwrap();
        let transaction = transaction(&base, None, &"2".repeat(40));

        let published = publish(&router, base, &transaction, capsule(&transaction))
            .await
            .unwrap();

        let head = read_ref_head(&router, published.record().root(), "refs/heads/main")
            .await
            .unwrap();
        let transaction_id = transaction.id().unwrap();
        assert_eq!(head.visible.transaction_id(), Some(transaction_id.as_str()));
    }

    #[tokio::test]
    async fn retried_lost_ref_creation_reply_reconciles_as_committed_success() {
        let inner = Arc::new(InMemory::new());
        let seed_store = Store::new(inner.clone());
        let seed_router = StoreLayout::new(seed_store, "repositories/test".to_owned());
        initialize(&seed_router, &"1".repeat(64), "refs/heads/main")
            .await
            .unwrap();
        let fault_store = Store::with_retry(
            Arc::new(LostHeadReplyStore {
                inner,
                head_path: seed_router
                    .capsule_ref_head_path(&crab_metadata::capsule_protocol::capsule_ref_name_key(
                        "refs/heads/feature",
                    ))
                    .to_string(),
                lost: AtomicBool::new(false),
                reject: AtomicBool::new(false),
                reject_once: AtomicBool::new(false),
            }),
            crab_storage::RetryPolicy {
                max_attempts: 2,
                base: std::time::Duration::ZERO,
                cap: std::time::Duration::ZERO,
            },
        );
        let router = StoreLayout::new(fault_store, "repositories/test".to_owned());
        let base = open_root(&router).await.unwrap();
        let transaction = CapsuleTransaction::new(
            base.record().digest(),
            vec![CapsuleRefEdit::new(
                "refs/heads/feature",
                None,
                Some("2".repeat(40)),
                None,
            )],
        )
        .unwrap();

        let published = publish(&router, base, &transaction, capsule(&transaction))
            .await
            .unwrap();

        let head = read_ref_head(&router, published.record().root(), "refs/heads/feature")
            .await
            .unwrap();
        assert_eq!(
            head.visible.transaction_id(),
            Some(transaction.id().unwrap().as_str())
        );
    }

    #[tokio::test]
    async fn rejected_ref_head_update_is_commit_uncertain() {
        let inner = Arc::new(InMemory::new());
        let seed_store = Store::new(inner.clone());
        let seed_router = StoreLayout::new(seed_store.clone(), "repositories/test".to_owned());
        initialize(&seed_router, &"1".repeat(64), "refs/heads/main")
            .await
            .unwrap();
        let fault_store = Store::with_retry(
            Arc::new(LostHeadReplyStore {
                inner,
                head_path: seed_router
                    .capsule_ref_head_path(&crab_metadata::capsule_protocol::capsule_ref_name_key(
                        "refs/heads/main",
                    ))
                    .to_string(),
                lost: AtomicBool::new(false),
                reject: AtomicBool::new(true),
                reject_once: AtomicBool::new(false),
            }),
            crab_storage::RetryPolicy {
                max_attempts: 1,
                base: std::time::Duration::ZERO,
                cap: std::time::Duration::ZERO,
            },
        );
        let router = StoreLayout::new(fault_store, "repositories/test".to_owned());
        let base = open_root(&router).await.unwrap();
        let transaction = transaction(&base, None, &"2".repeat(40));

        let error = publish(&router, base, &transaction, capsule(&transaction))
            .await
            .expect_err("a visibility write that cannot be verified must fail closed");
        assert!(matches!(
            error,
            WriteError::CapsuleCommitUncertain { transaction_id, .. }
                if transaction_id == transaction.id().unwrap()
        ));
    }

    #[tokio::test]
    async fn ref_mismatch_fails_before_capsule_upload() {
        let observer = Arc::new(RecordingObserver::default());
        let store = Store::new(Arc::new(InMemory::new())).with_storage_observer(observer.clone());
        let router = StoreLayout::new(store.clone(), "repositories/test".to_owned());
        let initial = initialize(&router, &"1".repeat(64), "refs/heads/main")
            .await
            .unwrap();
        let transaction = transaction(&initial, Some(&"9".repeat(40)), &"2".repeat(40));
        let capsule = capsule(&transaction);
        observer.observations.lock().unwrap().clear();

        let error = publish(&router, initial, &transaction, capsule)
            .await
            .expect_err("expected-old mismatch must fail");

        assert!(matches!(error, WriteError::RefChanged { .. }));
        assert!(
            observer
                .observations
                .lock()
                .unwrap()
                .iter()
                .all(|observation| observation.operation != StorageOperation::Put)
        );
    }
}
