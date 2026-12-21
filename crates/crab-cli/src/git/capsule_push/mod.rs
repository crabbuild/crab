//! Canonical protocol-v2 Git push path.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bytes::Bytes;
use crab_staging::StagingAreaReadOnly;
use crab_write::capsule_protocol::PinnedGitRoot;
use crab_xet::hash::MerkleHash;
use gix_object::{Exists, Find, FindHeader};
use tokio_util::sync::CancellationToken;
use tokio_util::task::AbortOnDropHandle;

use crate::core::error::{CrabError, Result, check_cancelled};
use crate::core::metrics::Metrics;
use crate::git::pack::{
    PushPackConfig, RemotePackExclusions, generate_push_pack_files_with_exclusions,
    install_generated_pack_file,
};
use crate::git::push::{
    PushConfig, PushRejectReason, PushResult, PushTransferStats, RefPushOutcome, RefUpdate,
    check_ref_update, duplicate_destination_result,
};
use crate::git::remote_helper::PushSpec;

mod shared_visibility;
mod small_pack;

const LOCAL_OBJECT_ALLOCATION_BYTES: usize = 64 * 1024 * 1024;
// A global pass rereads all captured refs. Amortize it across four ordinary
// per-ref tiers instead of repeating that work at each tier boundary.
const CATALOG_CHECKPOINT_THRESHOLD: usize = 128;

/// Publish one remote-helper push batch through per-ref capsule heads.
///
/// Ref policy and Git-integrity checks complete before immutable pointer data is
/// uploaded. A single-ref head CAS or the per-attempt multi-ref transaction
/// protocol publishes refs; failed preparation can leave only safe immutable orphans.
#[expect(
    clippy::too_many_arguments,
    reason = "push pipeline dependencies are explicit"
)]
pub async fn run(
    config: &PushConfig,
    specs: &[PushSpec],
    store: &crate::storage::store::Store,
    router: &crate::storage::StoreLayout,
    advertised: Option<crab_read::capsule_protocol::CapsuleRefView>,
    hidden_ref_patterns: &[String],
    staging: Option<&Arc<StagingAreaReadOnly>>,
    caching_store: Option<&crab_cache_store::CachingStore>,
    metrics: Option<&Metrics>,
    cancel: &CancellationToken,
) -> Result<(
    PushResult,
    Option<crab_read::capsule_protocol::CapsuleRefView>,
)> {
    let ticker = config.progress.as_ref().and_then(|progress| {
        progress.begin_discovery();
        progress.start_ticker().map(|(handle, cancel)| {
            // Dropping the publication future must not detach its redraw task.
            let stop_on_drop = cancel.clone().drop_guard();
            (AbortOnDropHandle::new(handle), cancel, stop_on_drop)
        })
    });
    // Keep the plan and direct publication futures off callers' stacks.
    // Both paths can nest a full checkpoint capture inside a push.
    let result = Box::pin(async {
        validate_publication_plan_context(config)?;
        let Some(plan_id) = config.mirror_plan_id.as_deref() else {
            return push_in_batches(
                config,
                specs,
                store,
                router,
                advertised,
                &BTreeMap::new(),
                hidden_ref_patterns,
                staging,
                caching_store,
                metrics,
                cancel,
            )
            .await
            .map(|(result, view, _)| (result, view));
        };
        let layout = crab_storage::StoreLayout::with_global_prefix(
            store.as_storage().clone(),
            router.repo_prefix().to_owned(),
            router.global_prefix().to_owned(),
        );
        crab_remote::publication::with_capsule_plan(
            store.as_storage(),
            &layout,
            plan_id,
            config.lock_ttl,
            cancel,
            |cancel| async move {
                push_in_batches(
                    config,
                    specs,
                    store,
                    router,
                    advertised,
                    &BTreeMap::new(),
                    hidden_ref_patterns,
                    staging,
                    caching_store,
                    metrics,
                    &cancel,
                )
                .await
                .map(|(result, view, _)| (result, view))
            },
        )
        .await
    })
    .await;
    if let Some(progress) = &config.progress {
        progress.finish(result.as_ref().is_ok_and(|(result, _)| result.all_ok()));
    }
    if let Some((handle, cancel, _stop_on_drop)) = ticker {
        cancel.cancel();
        let _ = handle.await;
    }
    result
}

fn validate_publication_plan_context(config: &PushConfig) -> Result<()> {
    let Some(plan_id) = config.mirror_plan_id.as_deref() else {
        return Ok(());
    };
    if plan_id.len() != 64
        || !plan_id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
    {
        return Err(CrabError::Protocol(
            "mirror plan identity must be 64 lowercase hexadecimal characters".to_owned(),
        ));
    }
    Ok(())
}

/// One publication attempt over a set of refspecs.
#[expect(
    clippy::large_enum_variant,
    reason = "one short-lived value per publication attempt"
)]
enum Attempt {
    /// `published` maps every ref this attempt committed to its new tip.
    Finished {
        result: PushResult,
        view: Option<crab_read::capsule_protocol::CapsuleRefView>,
        published: BTreeMap<String, String>,
    },
    /// The refs' combined visibility proof exceeds its bound. Nothing was
    /// uploaded, and the caller may publish the refs in smaller batches.
    ProofTooLarge(crab_read::capsule_protocol::CapsuleRefView),
}

impl Attempt {
    fn finished(
        result: PushResult,
        view: Option<crab_read::capsule_protocol::CapsuleRefView>,
    ) -> Self {
        Self::Finished {
            result,
            view,
            published: BTreeMap::new(),
        }
    }
}

/// Publish `specs`, halving any non-atomic set whose visibility proof is too large.
///
/// Each batch commits its own capsule and returns the tips it published. Later
/// batches exclude those tips, so their packs do not upload the objects again.
#[expect(
    clippy::too_many_arguments,
    reason = "push pipeline dependencies are explicit"
)]
async fn push_in_batches(
    config: &PushConfig,
    specs: &[PushSpec],
    store: &crate::storage::store::Store,
    router: &crate::storage::StoreLayout,
    advertised: Option<crab_read::capsule_protocol::CapsuleRefView>,
    known_refs: &BTreeMap<String, String>,
    hidden_ref_patterns: &[String],
    staging: Option<&Arc<StagingAreaReadOnly>>,
    caching_store: Option<&crab_cache_store::CachingStore>,
    metrics: Option<&Metrics>,
    cancel: &CancellationToken,
) -> Result<(
    PushResult,
    Option<crab_read::capsule_protocol::CapsuleRefView>,
    BTreeMap<String, String>,
)> {
    // An advertisement obtained before the pin cannot prove a stable ref
    // epoch. Helper pushes and compound transactions retain full validation.
    let mut pin = None;
    // Ref decoding and reconciliation can fail after admission. Keep both
    // inside the cleanup boundary, just like upload and publication.
    let attempt = Box::pin(async {
        let mut advertised = advertised;
        let mut sources = None;
        if advertised.is_none()
            && specs.len() == 1
            && !specs[0].src.is_empty()
            && config.protected_push.is_none()
            && config.active_active_replication.is_none()
            && config.mirror_plan_id.is_none()
        {
            check_cancelled(cancel)?;
            let layout = crab_storage::StoreLayout::with_global_prefix(
                store.as_storage().clone(),
                router.repo_prefix().to_owned(),
                router.global_prefix().to_owned(),
            );
            let name = &specs[0].dst;
            let branch = (config.direct_ref_grants
                && name.starts_with("refs/heads/")
                && !specs[0].force
                && layout.store().staging_write_prefix().is_none())
            .then_some(name.as_str());
            // Overlap physical pack-index and source reads with the direct
            // grant lookup. Only the observed remote tip can bound the walk.
            let resumed = if branch.is_some() {
                let git_dir = config.git_dir.clone();
                let spec = specs[0].clone();
                let local =
                    tokio::task::spawn_blocking(move || LocalSources::open(git_dir, &[spec], true));
                let (remote, local) = tokio::join!(resume_branch(&layout, name), local);
                let resumed = remote?;
                sources = Some(local.map_err(std::io::Error::other)??);
                resumed
            } else {
                None
            };
            if let Some((active, view)) = resumed {
                advertised = Some(view);
                pin = Some(active);
            } else {
                let read = crab_read::capsule_protocol::PushHeads::capture(&layout, name);
                if let Some((active, heads)) =
                    PinnedGitRoot::open_with(layout.clone(), branch, read).await?
                {
                    let root = active.root().clone();
                    pin = Some(active);
                    advertised = Some(heads?.into_view(&layout, root).await?);
                }
            }
        }
        Box::pin(run_inner(
            config,
            pin.as_mut(),
            sources,
            false,
            specs,
            store,
            router,
            advertised,
            known_refs,
            hidden_ref_patterns,
            staging,
            caching_store,
            metrics,
            cancel,
        ))
        .await
    })
    .await;
    if let Some(pin) = pin
        && let Err(error) = pin.release().await
    {
        // The ref may already be committed. Sweep recovery can retire this
        // unique pin after quarantine without retrying the publication.
        tracing::warn!(%error, "direct Git pin cleanup failed");
    }
    let view = match attempt? {
        Attempt::Finished {
            result,
            view,
            published,
        } => return Ok((result, view, published)),
        Attempt::ProofTooLarge(view) => view,
    };
    let (first, rest) = specs.split_at(specs.len() / 2);
    tracing::info!(
        refs = specs.len(),
        first = first.len(),
        "Git visibility proof exceeds its bound; publishing the refs in smaller batches"
    );
    // Advertised refs remain valid pack exclusions after the first batch
    // replaces this view; the tips that batch publishes join them below.
    let mut known = known_refs.clone();
    known.extend(view.refs().clone());
    let (first_result, _, mut published) = match Box::pin(push_in_batches(
        config,
        first,
        store,
        router,
        Some(view),
        &known,
        hidden_ref_patterns,
        staging,
        caching_store,
        metrics,
        cancel,
    ))
    .await
    {
        Ok(done) => done,
        Err(error @ CrabError::PushPartialOutcome { .. }) => {
            return Err(with_unattempted(PushResult::empty(), rest, error));
        }
        Err(error) => return Err(error),
    };
    known.extend(published.clone());
    match Box::pin(push_in_batches(
        config,
        rest,
        store,
        router,
        None,
        &known,
        hidden_ref_patterns,
        staging,
        caching_store,
        metrics,
        cancel,
    ))
    .await
    {
        Ok((rest_result, view, rest_published)) => {
            published.extend(rest_published);
            Ok((merge_results(first_result, rest_result), view, published))
        }
        Err(error) => Err(with_unattempted(first_result, rest, error)),
    }
}

/// Combine the per-ref results of two committed batches.
fn merge_results(mut first: PushResult, rest: PushResult) -> PushResult {
    first.outcomes.extend(rest.outcomes);
    first.failure_stage = first.failure_stage.or(rest.failure_stage);
    first.transfer_stats = match (first.transfer_stats, rest.transfer_stats) {
        (Some(left), Some(right)) => Some(PushTransferStats {
            xorbs_uploaded: left.xorbs_uploaded + right.xorbs_uploaded,
            shards_uploaded: left.shards_uploaded + right.shards_uploaded,
            xorb_bytes_uploaded: left.xorb_bytes_uploaded + right.xorb_bytes_uploaded,
        }),
        (left, right) => left.or(right),
    };
    first
}

/// Report a batch failure without hiding refs that earlier batches committed.
///
/// Refs the failing batches never settled are rejected with the failure's reason.
fn with_unattempted(mut committed: PushResult, specs: &[PushSpec], error: CrabError) -> CrabError {
    let source = match error {
        CrabError::PushPartialOutcome { outcomes, source } => {
            committed.outcomes.extend(outcomes.outcomes);
            source
        }
        error => Box::new(error),
    };
    let reason = PushRejectReason::from_error(&source);
    for spec in specs {
        committed
            .outcomes
            .entry(spec.dst.clone())
            .or_insert_with(|| RefPushOutcome::Rejected(reason.clone()));
    }
    CrabError::PushPartialOutcome {
        outcomes: Box::new(committed),
        source,
    }
}

async fn resume_branch(
    layout: &crab_storage::StoreLayout<crab_storage::Store>,
    name: &str,
) -> Result<Option<(PinnedGitRoot, crab_read::capsule_protocol::CapsuleRefView)>> {
    let Some((active, head, etag)) = PinnedGitRoot::resume_branch(layout.clone(), name).await?
    else {
        return Ok(None);
    };
    let view = crab_read::capsule_protocol::push_view_from_receipt(
        layout,
        active.root().clone(),
        head,
        etag,
    )
    .await?;
    Ok(Some((active, view)))
}

/// Publish one item of a direct stream, draining the CAS before returning.
pub(crate) async fn stream_update(
    session: &mut Option<PinnedGitRoot>,
    config: &PushConfig,
    spec: &PushSpec,
    router: &crate::storage::StoreLayout,
    hidden: &[String],
    cancel: &CancellationToken,
) -> Result<PushResult> {
    let store = router.store();
    let layout = crab_storage::StoreLayout::with_global_prefix(
        store.as_storage().clone(),
        router.repo_prefix().to_owned(),
        router.global_prefix().to_owned(),
    );
    // A resumed grant authorizes only the observed predecessor. Each later
    // item must consume an acknowledged receipt or reread the head.
    let (pin, view) = if let Some(pin) = session {
        let view = match pin.take_receipt() {
            Some((head, etag))
                if head.ref_name() == spec.dst
                    && head.visible(&BTreeSet::new()).oid() != Some(spec.src.as_str()) =>
            {
                Some(
                    crab_read::capsule_protocol::push_view_from_receipt(
                        &layout,
                        pin.root().clone(),
                        head,
                        etag,
                    )
                    .await?,
                )
            }
            // A no-op has no conditional write to detect a revoked grant.
            _ => {
                let view = crab_read::capsule_protocol::open_ref_view_from_root_for_push(
                    &layout,
                    pin.root().clone(),
                    &BTreeSet::from([spec.dst.clone()]),
                )
                .await?;
                let version = view
                    .push_ref_head_bases()
                    .get(&spec.dst)
                    .and_then(Option::as_ref)
                    .map(|(_, etag)| etag);
                pin.confirm_observation(&spec.dst, version).await?;
                Some(view)
            }
        };
        (pin, view)
    } else {
        let grant = (config.direct_ref_grants && layout.store().staging_write_prefix().is_none())
            .then_some(spec.dst.as_str());
        if let Some(branch) = grant
            && let Some((pin, view)) = resume_branch(&layout, branch).await?
        {
            (session.insert(pin), Some(view))
        } else {
            let (pin, ()) = PinnedGitRoot::open_with(layout, grant, std::future::ready(()))
                .await?
                .ok_or_else(|| {
                    CrabError::Protocol(
                        "direct publication unavailable. Retry with crab push".into(),
                    )
                })?;
            (session.insert(pin), None)
        }
    };
    match Box::pin(run_inner(
        config,
        Some(pin),
        None,
        true,
        std::slice::from_ref(spec),
        store,
        router,
        view,
        &BTreeMap::new(),
        hidden,
        None,
        None,
        None,
        cancel,
    ))
    .await?
    {
        Attempt::Finished { result, .. } => Ok(result),
        Attempt::ProofTooLarge(_) => Err(CrabError::Protocol(
            "single-ref proof exceeds its bound".into(),
        )),
    }
}

struct LocalSources {
    git_dir: PathBuf,
    common_git_dir: PathBuf,
    database: gix_odb::Handle,
    source_oids: HashMap<String, String>,
    peeled: BTreeMap<String, String>,
}

impl LocalSources {
    fn open(git_dir: Option<PathBuf>, specs: &[PushSpec], prefetch: bool) -> Result<Self> {
        let git_dir = git_dir.map_or_else(super::discover::discover_git_dir, Ok)?;
        let common_git_dir = super::discover::resolve_common_dir(&git_dir);
        let source_names = specs
            .iter()
            .filter(|spec| !spec.src.is_empty())
            .map(|spec| spec.src.as_str())
            .collect::<Vec<_>>();
        // Keep the physical pack indexes open across ancestry, exclusion and
        // pointer checks within one push. Never carry this handle across updates.
        let mut database = local_objects(&common_git_dir)?;
        let source_oids = crab_git::ref_resolve::resolve_refs_batch_at(&git_dir, &source_names)?;
        let peeled = if prefetch
            && let [spec] = specs
            && let Some(source) = source_oids.get(&spec.src)
            && let Ok(oid) = gix_hash::ObjectId::from_hex(source.as_bytes())
            && small_pack::prime_branch(&mut database, oid)
        {
            BTreeMap::new()
        } else {
            crab_git::tag::peeled_revision_targets_at(
                &common_git_dir,
                &source_oids
                    .iter()
                    .map(|(name, oid)| (name.clone(), oid.clone()))
                    .collect(),
            )?
        };
        Ok(Self {
            git_dir,
            common_git_dir,
            database,
            source_oids,
            peeled,
        })
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "push pipeline dependencies are explicit"
)]
async fn run_inner(
    config: &PushConfig,
    mut pin: Option<&mut PinnedGitRoot>,
    sources: Option<LocalSources>,
    streaming: bool,
    specs: &[PushSpec],
    store: &crate::storage::store::Store,
    router: &crate::storage::StoreLayout,
    advertised: Option<crab_read::capsule_protocol::CapsuleRefView>,
    known_refs: &BTreeMap<String, String>,
    hidden_ref_patterns: &[String],
    staging: Option<&Arc<StagingAreaReadOnly>>,
    caching_store: Option<&crab_cache_store::CachingStore>,
    metrics: Option<&Metrics>,
    cancel: &CancellationToken,
) -> Result<Attempt> {
    if let Some(result) = duplicate_destination_result(specs) {
        return Ok(Attempt::finished(result, advertised));
    }
    if cancel.is_cancelled() {
        return Err(CrabError::Cancelled);
    }
    // Reviewed plan admission encloses this operation, including no-op batches.
    // Returning earlier would let an attempted plan bypass its replay fence.
    if specs.is_empty() {
        return Ok(Attempt::finished(PushResult::empty(), advertised));
    }

    let layout = crab_storage::StoreLayout::with_global_prefix(
        store.as_storage().clone(),
        router.repo_prefix().to_owned(),
        router.global_prefix().to_owned(),
    );
    let view = if let Some(view) = advertised {
        view
    } else {
        let root = match pin.as_deref() {
            Some(pin) => pin.root().clone(),
            None => crab_write::capsule_protocol::open_root(&layout).await?,
        };
        let requested_refs = specs
            .iter()
            .map(|spec| spec.dst.clone())
            .collect::<BTreeSet<_>>();
        crab_read::capsule_protocol::open_ref_view_from_root_for_push(
            &layout,
            root,
            &requested_refs,
        )
        .await?
    };
    view.root_snapshot()
        .record()
        .root()
        .require_current_format()?;
    let base = view.root_snapshot().clone();
    let push_ref_head_bases = view.push_ref_head_bases().clone();
    let LocalSources {
        git_dir,
        common_git_dir,
        database,
        source_oids,
        peeled,
    } = match sources {
        Some(sources) => sources,
        None => LocalSources::open(config.git_dir.clone(), specs, false)?,
    };
    let hidden = hidden_ref_matcher(hidden_ref_patterns)?;
    let root = base.record().root();
    let linked_refs = root.linked_refs();
    if linked_refs
        && (config.active_active_replication.is_some() || config.protected_push.is_some())
    {
        return Err(CrabError::Protocol(
            "format 3 requires a standalone direct writer".into(),
        ));
    }
    let remote_refs = view.refs();
    let mut outcomes = HashMap::with_capacity(specs.len());
    let mut edits = Vec::with_capacity(specs.len());
    let mut updates = Vec::with_capacity(specs.len());
    let mut fast_forward_refs = BTreeSet::new();

    for spec in specs {
        if hidden.is_match(&spec.dst) {
            outcomes.insert(
                spec.dst.clone(),
                RefPushOutcome::Rejected(PushRejectReason::UnknownRefname {
                    name: spec.dst.clone(),
                }),
            );
            continue;
        }
        let current = remote_refs.get(&spec.dst).cloned();
        if config
            .expected_refs
            .get(&spec.dst)
            .is_some_and(|expected| expected != &current)
        {
            outcomes.insert(
                spec.dst.clone(),
                RefPushOutcome::Rejected(PushRejectReason::StaleInfo),
            );
            continue;
        }
        if spec.src.is_empty() {
            if current.is_none() {
                outcomes.insert(spec.dst.clone(), RefPushOutcome::Ok);
            } else if config.receive_deny_deletes {
                outcomes.insert(
                    spec.dst.clone(),
                    RefPushOutcome::Rejected(PushRejectReason::DenyDeletes),
                );
            } else if current_branch_is_denied(config, root.head(), &spec.dst) {
                outcomes.insert(
                    spec.dst.clone(),
                    RefPushOutcome::Rejected(PushRejectReason::DenyCurrentBranch),
                );
            } else {
                edits.push(crab_metadata::capsule_protocol::CapsuleRefEdit::new(
                    spec.dst.clone(),
                    current,
                    None,
                    None,
                ));
            }
            continue;
        }

        let new_oid = source_oids.get(&spec.src).cloned().ok_or_else(|| {
            CrabError::Internal(format!("resolved push source {} is absent", spec.src))
        })?;
        if current.as_deref() == Some(new_oid.as_str()) {
            outcomes.insert(spec.dst.clone(), RefPushOutcome::Ok);
            continue;
        }
        if current_branch_is_denied(config, root.head(), &spec.dst) {
            outcomes.insert(
                spec.dst.clone(),
                RefPushOutcome::Rejected(PushRejectReason::DenyCurrentBranch),
            );
            continue;
        }
        let mut update = RefUpdate {
            ref_name: spec.dst.clone(),
            old_sha: current.clone(),
            new_sha: new_oid.clone(),
            force: spec.force || config.expected_refs.contains_key(&spec.dst),
        };
        if let Some(old_oid) = current.as_deref() {
            let is_fast_forward = if spec.dst.starts_with("refs/tags/") {
                Some(false)
            } else {
                is_ancestor(&common_git_dir, &database, old_oid, &new_oid)?
            };
            let is_fast_forward = match is_fast_forward {
                Some(proven) => proven,
                // A forced rewrite need not have fetched the remote tip. The ref
                // lease was checked above; publication still compares the old tip.
                None if update.force && !config.receive_deny_non_fast_forwards => false,
                None => {
                    outcomes.insert(
                        spec.dst.clone(),
                        RefPushOutcome::Rejected(PushRejectReason::StaleInfo),
                    );
                    continue;
                }
            };
            let decision = if !is_fast_forward && config.receive_deny_non_fast_forwards {
                Err(PushRejectReason::DenyNonFastForward)
            } else {
                match check_ref_update(&update, is_fast_forward, None) {
                    crate::git::push::RefUpdateDecision::Proceed { .. } => Ok(()),
                    crate::git::push::RefUpdateDecision::Reject(reason) => Err(reason),
                }
            };
            if let Err(reason) = decision {
                outcomes.insert(spec.dst.clone(), RefPushOutcome::Rejected(reason));
                continue;
            }
            if is_fast_forward {
                // The expected tip was matched and ancestry proven. A lease on
                // its own does not make the pack a forced replacement.
                update.force = spec.force;
                fast_forward_refs.insert(spec.dst.clone());
            }
        }
        edits.push(crab_metadata::capsule_protocol::CapsuleRefEdit::new(
            spec.dst.clone(),
            current,
            Some(new_oid.clone()),
            peeled.get(&spec.src).cloned(),
        ));
        updates.push(update);
    }

    if let Some(blocked_by) = outcomes.iter().find_map(|(name, outcome)| {
        matches!(outcome, RefPushOutcome::Rejected(_)).then(|| name.clone())
    }) && config.atomic
    {
        for spec in specs {
            outcomes.entry(spec.dst.clone()).or_insert_with(|| {
                RefPushOutcome::Rejected(PushRejectReason::AtomicAbort {
                    blocked_by: blocked_by.clone(),
                })
            });
        }
        return Ok(Attempt::finished(PushResult::new(outcomes), Some(view)));
    }

    if edits.is_empty() {
        return Ok(Attempt::finished(PushResult::new(outcomes), Some(view)));
    }
    validate_candidate_namespace(remote_refs, &edits).map_err(|reason| {
        CrabError::Protocol(format!(
            "capsule-protocol ref transaction is invalid: {reason}"
        ))
    })?;
    if cancel.is_cancelled() {
        return Err(CrabError::Cancelled);
    }
    // A multi-ref proof does not depend on the pack, so size it first: an
    // oversized non-atomic push then splits before generating a pack it
    // could not publish. One ref keeps the pack-assisted fast-forward proof.
    let early_visibility = if edits.len() > 1 {
        match prepare_visibility_section(&common_git_dir, &edits, &fast_forward_refs, None, cancel)
            .await?
        {
            Ok(section) => Some(section),
            Err(_) if splittable(config, specs) => return Ok(Attempt::ProofTooLarge(view)),
            Err(limit) => return Err(limit.into()),
        }
    } else {
        None
    };

    if let Some(progress) = &config.progress {
        progress.begin_git_pack();
    }
    // Remote refs replace stale known values for the same names.
    let mut pack_refs = known_refs.clone();
    pack_refs.extend(remote_refs.clone());
    if !config.force_full_graph
        && updates.iter().any(|update| update.old_sha.is_none())
        && !pack_refs.contains_key(root.head())
        && !specs.iter().any(|spec| spec.dst == root.head())
        && !hidden.is_match(root.head())
    {
        // New destinations have no prior tip to exclude. Capture the published
        // default branch as a stable packing base; full visibility evidence is
        // still computed independently from the local Git graph below.
        let base_refs = BTreeSet::from([root.head().to_owned()]);
        let published_base = crab_read::capsule_protocol::open_ref_view_from_root_for_refs(
            &layout,
            base.clone(),
            &base_refs,
        )
        .await?;
        pack_refs.extend(published_base.refs().clone());
    }
    // Candidate discovery and the pushed pack must share one boundary: blobs
    // outside the probed history may otherwise enter the pack unclassified.
    let excluded_tips = pack_exclusions(&database, &pack_refs, config.force_full_graph);
    let shallow = gix_shallow::read(&common_git_dir.join("shallow"))
        .map_err(std::io::Error::other)?
        .map(|oids| oids.into_iter().collect::<Vec<_>>())
        .unwrap_or_default();
    let (candidates, small_pack) = if shallow.is_empty() {
        let direct = config.direct_ref_grants && pin.is_some() && fast_forward_refs.len() == 1;
        let limit = config.receive_max_input_size;
        let candidate_git_dir = common_git_dir.clone();
        let candidate_updates = updates.clone();
        let candidate_excluded = excluded_tips.clone().unwrap_or_default();
        let candidate_cancel = cancel.clone();
        tokio::task::spawn_blocking(move || {
            let mut objects = direct.then(small_pack::Objects::default);
            let pointers = incoming_native_candidates(
                &candidate_git_dir,
                &database,
                &candidate_updates,
                &candidate_excluded,
                &candidate_cancel,
                &mut objects,
            )?;
            // A partial probe proves nothing about the closure or its pointers.
            let pack = if pointers.as_ref().is_some_and(BTreeMap::is_empty)
                && let Some(objects) = objects
            {
                objects.prepare(limit, &candidate_cancel)?
            } else {
                None
            };
            Ok::<_, CrabError>((pointers, pack))
        })
        .await
        .map_err(std::io::Error::other)??
    } else {
        (None, None)
    };
    let (literals, admitted) = if candidates.as_ref().is_some_and(BTreeMap::is_empty) {
        (BTreeMap::new(), BTreeSet::new())
    } else {
        let capture = async {
            // Candidates exist only without a shallow boundary, so they need no
            // visibility. A probe miss proves that none was published as a
            // literal without reconciling the captured controls.
            if let Some(candidates) = &candidates {
                let keys = candidates.keys().cloned().collect::<Vec<_>>();
                let literals = crab_metadata::capsule_protocol::load_literal_evidence_from_root(
                    &layout, &base, &keys,
                )
                .await?;
                if literals
                    .iter()
                    .any(|(oid, size)| candidates.get(oid) != Some(size))
                {
                    return Err(CrabError::Protocol(
                        "literal Git blob length differs from authenticated catalog".to_owned(),
                    ));
                }
                return Ok((literals, BTreeSet::new()));
            }
            // Selected ref heads cannot admit history. Retain literal evidence and
            // complete current visibility from the very same reconciled controls.
            let (lookup, visibility) =
                crab_metadata::capsule_protocol::load_pointer_catalog_and_visibility_from_root(
                    &layout, &base,
                )
                .await?;
            let literals = lookup.all_literals(layout.store()).await?;
            let mut admitted = BTreeSet::new();
            if !literals.is_empty() && !shallow.is_empty() {
                let keys = shallow
                    .iter()
                    .map(|oid| oid.as_bytes().try_into())
                    .collect::<std::result::Result<Vec<[u8; 20]>, _>>()
                    .map_err(std::io::Error::other)?;
                let visible = visibility.contains_any(&keys).await?;
                admitted.extend(
                    shallow
                        .iter()
                        .copied()
                        .zip(visible)
                        .filter_map(|(oid, visible)| visible.then_some(oid)),
                );
            }
            Ok::<_, CrabError>((literals, admitted))
        };
        tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(CrabError::Cancelled),
            result = capture => result?,
        }
    };
    if !literals.is_empty() {
        let intent_git_dir = common_git_dir.clone();
        let intent_updates = updates.clone();
        let intent_literals = literals.clone();
        let intent_cancel = cancel.clone();
        let intent_maximum = config.receive_max_input_size;
        tokio::task::spawn_blocking(move || {
            verify_literal_intent(
                &intent_git_dir,
                &intent_updates,
                &intent_literals,
                &admitted,
                intent_maximum,
                &intent_cancel,
            )
        })
        .await
        .map_err(std::io::Error::other)??;
    }
    let prepared = if let Some(pack) = small_pack {
        pack
    } else {
        prepare_git_packs(
            &common_git_dir,
            &pack_refs,
            excluded_tips.as_deref(),
            &updates,
            config.receive_max_input_size,
            &literals,
        )
        .await?
    };
    if let Some(progress) = &config.progress {
        let bytes = prepared.pointers.iter().map(|pointer| pointer.size).sum();
        progress.set_pack_totals(prepared.pointers.len() as u64, bytes);
        progress.begin_push_preparation();
    }
    if !prepared.pointers.is_empty()
        && let Some(staging) = staging
        && !staging.unresolved_publication_intents()?.is_empty()
    {
        // A native add can install Git's pointer before its local publication
        // acknowledgement. Recover under the canonical index lock before admission.
        let worktree = gix::open(&git_dir)
            .map_err(|error| CrabError::Io(std::io::Error::other(error)))?
            .workdir()
            .map(Path::to_path_buf)
            .ok_or_else(|| {
                CrabError::StagingCorrupt(
                    "native publication recovery requires a Git working tree".to_owned(),
                )
            })?;
        super::index::reconcile_publication_intents(staging, &worktree, cancel).await?;
    }

    let staging_snapshot = capture_staging_snapshot(staging, &prepared.pointers)?;
    let visibility_section = match early_visibility {
        Some(section) => section,
        None => prepare_visibility_section(
            &common_git_dir,
            &edits,
            &fast_forward_refs,
            prepared.visibility_objects.clone(),
            cancel,
        )
        .await?
        .map_err(CrabError::from)?,
    };
    tracing::debug!(
        git_packs = prepared.packs.len(),
        pointers = prepared.pointers.len(),
        "prepared capsule-protocol Git payload"
    );
    // A plain CLI invocation discovers the worktree here. Only explicit
    // callers set config.git_dir. Streams already retain leaves in memory.
    if !streaming && let Some(active) = pin.as_deref_mut() {
        active.cache_leaves_in(&git_dir);
    }
    // Only an exact, Git-only fast-forward can use repository-only admission.
    // Shared uploads still need renewable protection through hint publication.
    let pin = pin.as_deref().filter(|pin| {
        prepared.pointers.is_empty()
            && prepared.lfs_delta_empty
            && fast_forward_refs.len() == 1
            && pin.live()
    });
    // A streamed receipt is only evidence for an exact successor CAS. Never
    // redirect it into namespace, shared-content or renewable publication.
    if streaming && pin.is_none() {
        return Err(CrabError::Protocol(
            "push --stdin needs an existing branch and a Git-only fast-forward. Use a separate crab push for this update".into(),
        ));
    }
    let gc_writer = if config.protected_push.is_some() || pin.is_some() {
        None
    } else {
        use crate::maintenance::GcWriterLeases;
        let global = router.global_prefix();
        let repo = router.repo_prefix();
        Some(if prepared.pointers.is_empty() {
            GcWriterLeases::acquire_git(store, global, repo, cancel).await?
        } else {
            GcWriterLeases::acquire(store, global, repo, cancel).await?
        })
    };
    let ref_names = edits
        .iter()
        .map(|edit| edit.ref_name().to_owned())
        .collect::<Vec<_>>();
    let published = edits
        .iter()
        .filter_map(|edit| Some((edit.ref_name().to_owned(), edit.new_oid()?.to_owned())))
        .collect::<BTreeMap<_, _>>();
    let changes_namespace = edits
        .iter()
        .any(|edit| edit.expected_old().is_none() != edit.new_oid().is_none());
    let lfs_tips = updates
        .iter()
        .map(|update| update.new_sha.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let lfs_remote_tips = if config.force_full_graph {
        Vec::new()
    } else {
        updates
            .iter()
            .filter_map(|update| update.old_sha.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>()
    };
    let mut xet_stats = super::xet_publication::XetPublicationStats::default();
    let mut pointer_delta = crab_metadata::capsule_protocol::PointerCatalog::new();
    // Preparation retains large proof maps under GC admission; heap-pin it so
    // serving and helper callers do not carry that state on their async stack.
    let publication: Result<Option<Option<crate::git::push::PushCommitMetadata>>> =
        Box::pin(async {
            // LFS bytes share the ref visibility boundary with Git and Xet data.
            // Publishing them here also covers mirror batches that own hook stdin.
            // The verified exact delta can prove absence without walking history
            // again. Positive or unproven ranges still need path/lock discovery.
            let lfs_objects = if prepared.lfs_delta_empty {
                Vec::new()
            } else {
                crate::lfs::publication::publish_reachable_objects(
                    store.as_storage().clone(),
                    router.repo_prefix().to_owned(),
                    common_git_dir.clone(),
                    lfs_tips,
                    lfs_remote_tips,
                    cancel,
                )
                .await?
            };
            let (prepared_pointer_delta, prepared_xet_stats) =
                super::xet_publication::prepare_delta(
                    &layout,
                    &base,
                    &prepared.pointers,
                    staging,
                    caching_store,
                    metrics,
                    config.upload_concurrency,
                    config.protected_push.is_none(),
                    config.progress.as_deref(),
                    cancel,
                )
                .await?;
            xet_stats = prepared_xet_stats;
            pointer_delta = prepared_pointer_delta;
            if config.protected_push.is_none()
                && let Some(replication) = config.active_active_replication.as_ref()
            {
                crate::replication::register_active_active_coordinator_for_repo(
                    store,
                    router,
                    replication,
                )
                .await?;
            }
            let transaction = match config.mirror_plan_id.as_deref() {
                Some(plan_id) => crab_metadata::capsule_protocol::CapsuleTransaction::for_plan(
                    base.record().digest(),
                    plan_id,
                    edits,
                )?,
                None => crab_metadata::capsule_protocol::CapsuleTransaction::new(
                    base.record().digest(),
                    edits,
                )?,
            };
            let mut sections = Vec::with_capacity(2);
            if !pointer_delta.is_empty() {
                sections.push(crab_metadata::capsule_protocol::CapsuleSection::new(
                    crab_metadata::capsule_protocol::CapsuleSectionKind::CatalogDelta,
                    pointer_delta.encode_delta()?,
                ));
            }
            if let Some(visibility_section) = visibility_section {
                sections.push(crab_metadata::capsule_protocol::CapsuleSection::new(
                    crab_metadata::capsule_protocol::CapsuleSectionKind::VisibilityDelta,
                    visibility_section,
                ));
            }
            let capsule = crab_metadata::capsule_protocol::Capsule::build(
                &transaction,
                prepared.packs,
                sections,
            )?;
            let capsule_size = capsule.bytes().len() as u64;
            if let Some(progress) = &config.progress {
                progress.set_git_upload_totals(1, 0, capsule.bytes().len() as u64);
                progress.begin_git_upload();
            }
            check_cancelled(cancel)?;
            if let Some(session) = config.protected_push.as_ref() {
                let _upload = config.progress.as_ref().and_then(|progress| {
                    progress.track_upload(
                        super::progress::UploadKind::Capsule,
                        "publish",
                        capsule.bytes().len() as u64,
                    )
                });
                let outcome = super::protected_push::finalize_capsule_push(
                    session,
                    store,
                    router,
                    &transaction,
                    capsule,
                    config.upload_concurrency,
                    cancel,
                )
                .await?;
                if let Some(progress) = &config.progress {
                    progress.add_git_upload_bytes(capsule_size);
                    progress.finish_git_pack_body();
                }
                return Ok(Some(outcome));
            }
            let payload_objects = if config.active_active_replication.is_some() {
                pointer_delta
                    .xorbs()
                    .keys()
                    .map(|hash| layout.xorb_path(hash).to_string())
                    .chain(
                        pointer_delta
                            .shards()
                            .keys()
                            .map(|hash| layout.shard_path(hash).to_string()),
                    )
                    .chain(lfs_objects)
                    .collect::<Vec<_>>()
            } else {
                Vec::new()
            };
            let result = if changes_namespace {
                let commit_layout = layout.clone();
                let commit_push_ref_head_bases = push_ref_head_bases.clone();
                // Namespace contention is not a semantic conflict: sibling ref
                // creations share the lease. Wait like every other publisher;
                // `lock_wait` governs contested refs, not their namespaces.
                crab_write::with_ref_namespaces(
                    layout.store(),
                    &layout,
                    &ref_names,
                    config.lock_ttl,
                    cancel,
                    |scoped| async move {
                        if scoped.is_cancelled() {
                            return Err(CrabError::Cancelled);
                        }
                        crab_write::capsule_protocol::validate_ref_namespace(
                            &commit_layout,
                            base.record().root(),
                            transaction.edits(),
                        )
                        .await?;
                        // Namespace changes nest publication inside both lease futures.
                        // Keep the full publication state out of each enclosing frame.
                        Box::pin(publish_capsule(
                            config,
                            &commit_layout,
                            base,
                            &transaction,
                            capsule,
                            &payload_objects,
                            &commit_push_ref_head_bases,
                            None,
                            &scoped,
                        ))
                        .await
                    },
                )
                .await
            } else {
                publish_capsule(
                    config,
                    &layout,
                    base,
                    &transaction,
                    capsule,
                    &payload_objects,
                    &push_ref_head_bases,
                    pin,
                    cancel,
                )
                .await
            };
            match result {
                Ok(CapsulePublishAttempt::Committed(outcome)) => Ok(Some(outcome.map(Into::into))),
                Ok(CapsulePublishAttempt::RefChanged) => Ok(None),
                Err(error) => Err(error),
            }
        })
        .await;
    if publication.as_ref().is_ok_and(Option::is_some)
        && let Some(progress) = &config.progress
    {
        progress.inc_git_pack();
        progress.set_phase(super::progress::NativePushProgress::PHASE_FINALIZING);
    }
    // A committed push roots every object it uploaded unless a post-commit
    // write below fails and may leave objects that no root references yet.
    let mut rooted = publication.as_ref().is_ok_and(Option::is_some);
    // Root visibility precedes advisory discovery, while global admission
    // still pins immutable hint pages until their own root becomes durable.
    let hint_indexed = if publication.as_ref().is_ok_and(Option::is_some)
        && layout.store().staging_write_prefix().is_none()
    {
        match crab_metadata::capsule_protocol::write_capsule_chunk_candidates(
            &layout,
            &pointer_delta,
            &xet_stats.origins,
            &|| cancel.is_cancelled(),
        )
        .await
        {
            Ok(()) => true,
            Err(error) => {
                tracing::warn!(%error, "capsule committed; chunk candidate index needs repair");
                rooted = false;
                false
            }
        }
    } else {
        false
    };
    // Linked refs defer even catalog checkpointing to standalone maintenance.
    // Fold the format-2 catalog before its per-ref suffix grows without
    // bound. Direct writers already retain GC admission; protected/replicated
    // publication cannot advertise new checkpoint objects through this root CAS.
    if publication.as_ref().is_ok_and(Option::is_some)
        && !linked_refs
        && gc_writer.is_some()
        && config.active_active_replication.is_none()
        && layout.store().staging_write_prefix().is_none()
        && xet_stats.pending_catalog_capsules >= CATALOG_CHECKPOINT_THRESHOLD
    {
        let maintenance = crab_write::generation::with_generation_owner::<_, CrabError>(
            layout.store(),
            &layout,
            config.lock_ttl,
            cancel,
            async {
                // Keep the checkpoint capture out of the generation owner's
                // stack while it acquires and renews the writer fences.
                Box::pin(crab_remote::checkpoint::publish_capsule_checkpoint(
                    &layout,
                    CATALOG_CHECKPOINT_THRESHOLD as u32,
                    crab_metadata::capsule_protocol::MAX_CATALOG_BYTES,
                    cancel,
                ))
                .await?;
                Ok(())
            },
        );
        // This ref is already committed. Failed maintenance leaves its previous
        // exact root intact and must not turn that acknowledgement into rejection.
        if let Err(error) = Box::pin(maintenance).await {
            tracing::warn!(%error, "capsule committed; catalog checkpoint maintenance failed");
            rooted = false;
        }
    }
    let release = match gc_writer {
        // Only a fully rooted, uncancelled push may skip the probe that keeps
        // an expired, uncommitted claim quarantined against in-flight writes.
        Some(writer) if rooted && !cancel.is_cancelled() => writer.release_committed().await,
        Some(writer) => writer.release().await,
        None => Ok(()),
    };
    let committed = match (publication, release) {
        (Ok(Some(committed)), release) => {
            // Visibility already owns the uploaded payload. Late cancellation
            // or fence cleanup failure cannot turn that commit into rejection.
            if let Err(error) = release {
                tracing::warn!(%error, "capsule committed; GC admission cleanup requires repair");
            }
            Some(committed)
        }
        (Ok(None), release) => {
            release?;
            None
        }
        (Err(error), release) => {
            if let Err(release_error) = release {
                tracing::warn!(
                    error = %release_error,
                    "capsule-protocol GC admission release failed after push failure"
                );
            }
            return Err(error);
        }
    };
    if let Some(active_active_commit) = committed {
        // A Git-only publication cannot invalidate any chunk misses. Avoid
        // taking the candidate database's SQLite write lock for an empty set.
        if hint_indexed && !pointer_delta.xorbs().is_empty() {
            let cache_path = crate::cache::add_remote_candidate_cache_path(
                &crate::cache::default_cache_root(),
                &store.bucket_identity(),
                layout.global_prefix(),
            );
            if cache_path.is_file() {
                let hashes = pointer_delta
                    .xorbs()
                    .values()
                    .flat_map(|entry| entry.chunks())
                    .filter_map(|chunk| MerkleHash::from_hex(chunk.hash()).ok())
                    .collect::<Vec<_>>();
                let invalidation = tokio::task::spawn_blocking(move || {
                    crate::cache::add_remote_candidates::AddRemoteCandidateCache::open(&cache_path)
                        .and_then(|cache| cache.forget_negatives(&hashes))
                })
                .await;
                if !matches!(invalidation, Ok(Ok(()))) {
                    tracing::warn!("capsule committed; candidate cache invalidation failed");
                }
            }
        }
        if let Some(snapshot) = staging_snapshot
            && let Err(error) = snapshot.commit()
        {
            tracing::warn!(%error, "capsule committed; local staging cleanup needs maintenance");
        }
        for ref_name in ref_names {
            outcomes.insert(ref_name, RefPushOutcome::Ok);
        }
        let result = match active_active_commit {
            Some(outcome) => PushResult::new(outcomes).with_active_active_commit(outcome),
            None => PushResult::new(outcomes),
        };
        return Ok(Attempt::Finished {
            result: result.with_transfer_stats(PushTransferStats {
                xorbs_uploaded: xet_stats.xorbs_uploaded,
                shards_uploaded: xet_stats.shards_uploaded,
                xorb_bytes_uploaded: xet_stats.xorb_bytes_uploaded,
            }),
            view: None,
            published,
        });
    }
    for ref_name in ref_names {
        outcomes.insert(
            ref_name,
            RefPushOutcome::Rejected(PushRejectReason::StaleInfo),
        );
    }
    Ok(Attempt::finished(PushResult::new(outcomes), None))
}

fn capture_staging_snapshot(
    staging: Option<&Arc<StagingAreaReadOnly>>,
    pointers: &[crab_types::pointer::Pointer],
) -> Result<Option<crab_staging::StagingPushSnapshot>> {
    let Some(staging) = staging.filter(|_| !pointers.is_empty()) else {
        return Ok(None);
    };
    // Fence sibling retirement before selecting local roots; snapshot pins
    // then protect exactly those leases through upload and the ref transition.
    let snapshot = crab_staging::StagingPushSnapshot::begin(
        Arc::clone(staging),
        uuid::Uuid::now_v7().to_string(),
    )?;
    let hashes = pointers
        .iter()
        .map(|pointer| MerkleHash::from(pointer.file_hash))
        .collect::<Vec<_>>();
    let selected = super::push_staging::recipes_for_selected_pointers(staging, &hashes)?;
    for pointer in pointers {
        if let Some(Some(recipe)) = selected.get(&MerkleHash::from(pointer.file_hash))
            && recipe.file_size() != pointer.size
        {
            return Err(CrabError::StagingCorrupt(
                "selected push recipe disagrees with pointer size".to_owned(),
            ));
        }
    }
    let recipes = selected.into_values().flatten().collect::<Vec<_>>();
    if recipes.is_empty() {
        return Ok(None);
    }
    snapshot.capture(&recipes)?;
    Ok(Some(snapshot))
}

enum CapsulePublishAttempt {
    Committed(Option<crab_coordination::write_coordinator::CommitOutcome>),
    RefChanged,
}

#[expect(
    clippy::too_many_arguments,
    reason = "the root pin must stay borrowed through ref publication"
)]
async fn publish_capsule(
    config: &PushConfig,
    layout: &crab_storage::StoreLayout<crab_storage::Store>,
    base: crab_metadata::capsule_protocol::RootSnapshot,
    transaction: &crab_metadata::capsule_protocol::CapsuleTransaction,
    capsule: crab_metadata::capsule_protocol::Capsule,
    payload_objects: &[String],
    push_ref_head_bases: &BTreeMap<String, Option<(Bytes, crab_storage::ETag)>>,
    pin: Option<&PinnedGitRoot>,
    cancel: &CancellationToken,
) -> Result<CapsulePublishAttempt> {
    check_cancelled(cancel)?;
    let capsule_size = capsule.bytes().len() as u64;
    let upload = config.progress.as_ref().and_then(|progress| {
        progress.track_upload(
            super::progress::UploadKind::Capsule,
            "publish",
            capsule.bytes().len() as u64,
        )
    });
    let Some(replication) = config.active_active_replication.as_ref() else {
        let linked = base.record().root().linked_refs();
        let digest = linked.then(|| base.record().digest().to_owned());
        let publish = async {
            let finish_upload = || {
                drop(upload);
                if let Some(progress) = &config.progress {
                    progress.add_git_upload_bytes(capsule_size);
                    progress.finish_git_pack_body();
                }
            };
            let backlog = if let Some(pin) = pin {
                pin.publish(transaction, capsule, push_ref_head_bases, cancel)
                    .await?;
                finish_upload();
                pin.linked_backlog()
            } else {
                let prepared =
                    crab_write::capsule_protocol::prepare_publication_with_ref_head_bases(
                        layout,
                        base,
                        transaction,
                        capsule,
                        push_ref_head_bases,
                    )
                    .await?;
                finish_upload();
                if cancel.is_cancelled() {
                    return Err(crab_write::WriteError::Cancelled);
                }
                let backlog = prepared.linked_backlog();
                crab_write::capsule_protocol::publish_prepared(layout, prepared).await?;
                backlog
            };
            if let Some(digest) = digest
                && config.mirror_plan_id.is_none()
                && layout.store().staging_write_prefix().is_none()
            {
                crate::cmd::post_push::committed(layout, &digest, backlog);
            }
            Ok(())
        }
        .await;
        return match publish {
            Ok(()) => Ok(CapsulePublishAttempt::Committed(None)),
            Err(crab_write::WriteError::RefChanged { .. }) => Ok(CapsulePublishAttempt::RefChanged),
            Err(error) => Err(error.into()),
        };
    };
    let coordinator =
        config
            .active_active_coordinator
            .as_ref()
            .ok_or_else(|| CrabError::Configuration {
                key: "replication.coordinator".to_owned(),
                origin: "protocol-v2 active-active push requires a live coordinator".to_owned(),
            })?;
    let prepared =
        crab_write::capsule_protocol::prepare_coordinated_publication_with_ref_head_bases(
            layout,
            base,
            transaction,
            capsule,
            push_ref_head_bases,
        )
        .await?;
    drop(upload);
    if let Some(progress) = &config.progress {
        progress.add_git_upload_bytes(capsule_size);
        progress.finish_git_pack_body();
    }
    let descriptor = prepared.descriptor().clone();
    let refs = transaction
        .edits()
        .iter()
        .map(
            |edit| crab_coordination::write_coordinator::CoordinatedRefUpdate {
                name: edit.ref_name().to_owned(),
                expected: edit.expected_old().map(str::to_owned),
                new: edit.new_oid().map(str::to_owned),
            },
        )
        .collect::<Vec<_>>();
    let mut uploaded_objects = BTreeSet::new();
    uploaded_objects.insert(layout.capsule_path(&descriptor.run_hash).to_string());
    uploaded_objects.extend(payload_objects.iter().cloned());
    if let Some(plan_id) = transaction.plan_id() {
        uploaded_objects.insert(layout.capsule_plan_intent_path(plan_id).to_string());
    }
    let plan = crate::replication::plan_active_active_capsule_push(
        replication,
        config.active_active_writer.as_deref(),
        descriptor,
        refs,
        uploaded_objects.into_iter().collect(),
    )?;
    check_cancelled(cancel)?;
    let mut outcome = match crab_coordination::write_coordinator::commit_uploaded_push_refs(
        coordinator.as_ref(),
        plan.request.clone(),
    )
    .await
    {
        Ok(outcome) => outcome,
        Err(crab_coordination::CoordinationError::NonFastForward { .. }) => {
            return Ok(CapsulePublishAttempt::RefChanged);
        }
        Err(error) => return Err(error.into()),
    };
    match crab_write::capsule_protocol::materialize_coordinated_publication(layout, prepared).await
    {
        Ok(_) => {
            match coordinator
                .as_ref()
                .mark_region_materialized(&outcome.operation_id, &plan.request.region)
                .await
            {
                Ok(state) => outcome.state = state,
                Err(error) => tracing::warn!(
                    %error,
                    operation_id = %outcome.operation_id,
                    "protocol-v2 coordinator commit succeeded; materialization acknowledgement requires repair"
                ),
            }
        }
        Err(error) => tracing::warn!(
            %error,
            operation_id = %outcome.operation_id,
            "protocol-v2 coordinator commit succeeded; local capsule materialization requires repair"
        ),
    }
    Ok(CapsulePublishAttempt::Committed(Some(outcome)))
}

fn prepare_visibility_delta(
    git_dir: &Path,
    edits: &[crab_metadata::capsule_protocol::CapsuleRefEdit],
    fast_forward_refs: &BTreeSet<String>,
    fast_forward_pack_objects: Option<&[gix_hash::ObjectId]>,
    cancel: &CancellationToken,
) -> Result<Option<crab_metadata::capsule_protocol::CapsuleVisibilityDelta>> {
    check_cancelled(cancel)?;
    let maximum = usize::try_from(crab_metadata::git_visibility::MAX_GIT_VISIBILITY_OBJECTS)
        .map_err(|_| CrabError::Internal("Git visibility limit does not fit usize".to_owned()))?;
    let mut shared =
        shared_visibility::prepare_replacements(git_dir, edits, fast_forward_refs, cancel)?;
    let mut visibility = BTreeMap::new();
    for edit in edits {
        check_cancelled(cancel)?;
        let Some(new_oid) = edit.new_oid() else {
            continue;
        };
        let evidence = if let Some(added) = shared.remove(edit.ref_name()) {
            crab_metadata::git_visibility::GitVisibilityEdit {
                version: crab_metadata::git_visibility::GIT_VISIBILITY_EDIT_VERSION,
                old_oid: edit.expected_old().map(str::to_owned),
                new_oid: new_oid.to_owned(),
                replaces: true,
                added,
                removed: crab_metadata::git_visibility::GitVisibilityObjects::default(),
            }
        } else if let Some(pack_objects) = fast_forward_pack_objects
            && edits.len() == 1
            && fast_forward_refs.contains(edit.ref_name())
            && let Some(old_oid) = edit.expected_old()
            && let Ok(new_object_id) = gix_hash::ObjectId::from_hex(new_oid.as_bytes())
            && pack_objects.contains(&new_object_id)
        {
            // The pack excludes only this ref's old tip, so its members are the
            // complete visibility delta; another excluded tip could hide new objects.
            crab_metadata::git_visibility::GitVisibilityEdit::from_delta_objects(
                Some(old_oid.to_owned()),
                new_oid.to_owned(),
                pack_objects.iter().map(ToString::to_string).collect(),
                Vec::new(),
            )
        } else if let Some(old_oid) = edit.expected_old()
            && fast_forward_refs.contains(edit.ref_name())
        {
            let added = super::push::enumerate_visibility_difference(
                git_dir,
                new_oid,
                Some(old_oid),
                maximum,
            )?
            .ok_or_else(|| visibility_limit_error(edit.ref_name()))?;
            crab_metadata::git_visibility::GitVisibilityEdit::from_delta_objects(
                Some(old_oid.to_owned()),
                new_oid.to_owned(),
                added,
                Vec::new(),
            )
        } else {
            // Git's negative revision ranges can include shared trees and blobs.
            // Only proven fast-forwards may reuse the old closure; subtracting
            // such a range on a rewrite can revoke still-reachable objects.
            let objects =
                super::push::enumerate_visibility_difference(git_dir, new_oid, None, maximum)?
                    .ok_or_else(|| visibility_limit_error(edit.ref_name()))?;
            crab_metadata::git_visibility::GitVisibilityEdit::from_replacement_objects(
                edit.expected_old().map(str::to_owned),
                new_oid.to_owned(),
                objects,
            )
        };
        evidence.validate()?;
        visibility.insert(edit.ref_name().to_owned(), evidence);
    }
    if visibility.is_empty() {
        Ok(None)
    } else {
        crab_metadata::capsule_protocol::CapsuleVisibilityDelta::new(visibility)
            .map(Some)
            .map_err(Into::into)
    }
}

/// Prove and encode the edits' visibility delta off the async runtime.
///
/// A shared graph can inspect a large physical history, so this blocking work
/// must not stall cancellation or lease supervision. The inner error is a
/// proof over its byte or object bound, which a non-atomic push may split.
async fn prepare_visibility_section(
    git_dir: &Path,
    edits: &[crab_metadata::capsule_protocol::CapsuleRefEdit],
    fast_forward_refs: &BTreeSet<String>,
    fast_forward_pack_objects: Option<Vec<gix_hash::ObjectId>>,
    cancel: &CancellationToken,
) -> Result<std::result::Result<Option<Bytes>, crab_metadata::error::MetadataError>> {
    let git_dir = git_dir.to_owned();
    let edits = edits.to_vec();
    let fast_forward_refs = fast_forward_refs.clone();
    let cancel = cancel.clone();
    tokio::task::spawn_blocking(move || {
        let Some(delta) = prepare_visibility_delta(
            &git_dir,
            &edits,
            &fast_forward_refs,
            fast_forward_pack_objects.as_deref(),
            &cancel,
        )?
        else {
            return Ok(Ok(None));
        };
        match delta.encode() {
            Ok(section) => Ok(Ok(Some(section))),
            Err(limit @ crab_metadata::error::MetadataError::VisibilityProofLimit { .. }) => {
                Ok(Err(limit))
            }
            Err(error) => Err(error.into()),
        }
    })
    .await
    .map_err(|error| {
        CrabError::Internal(format!("Git visibility preparation worker failed: {error}"))
    })?
}

/// Whether an oversized proof may publish its refs in smaller batches.
///
/// Atomic pushes, reviewed plans, protected sessions and replicated commits
/// each promise one transaction, so they report the limit instead.
fn splittable(config: &PushConfig, specs: &[PushSpec]) -> bool {
    specs.len() > 1
        && !config.atomic
        && config.mirror_plan_id.is_none()
        && config.protected_push.is_none()
        && config.active_active_replication.is_none()
}

fn visibility_limit_error(ref_name: &str) -> CrabError {
    CrabError::Protocol(format!(
        "Git visibility for {ref_name} exceeds the protocol-v2 object limit"
    ))
}

fn current_branch_is_denied(config: &PushConfig, head: &str, destination: &str) -> bool {
    destination == head
        && config
            .receive_deny_current_branch
            .eq_ignore_ascii_case("refuse")
}

fn hidden_ref_matcher(patterns: &[String]) -> Result<globset::GlobSet> {
    let mut builder = globset::GlobSetBuilder::new();
    for pattern in patterns {
        builder.add(globset::Glob::new(pattern).map_err(|error| {
            CrabError::Protocol(format!("invalid transfer.hideRefs pattern: {error}"))
        })?);
    }
    builder.build().map_err(|error| {
        CrabError::Protocol(format!("invalid transfer.hideRefs patterns: {error}"))
    })
}

fn local_objects(git_dir: &Path) -> std::io::Result<gix_odb::Handle> {
    gix_odb::at_opts(
        git_dir.join("objects"),
        [],
        gix_odb::store::init::Options {
            alloc_limit_bytes: Some(LOCAL_OBJECT_ALLOCATION_BYTES),
            ..Default::default()
        },
    )
    // Reuse decoded delta bases across adjacent merge trees on the same
    // bounded handle. Every candidate still passes its checksum.
    .map(|objects| {
        objects.with_pack_cache(|| {
            Box::new(gix_pack::cache::lru::MemoryCappedHashmap::new(
                GENERATED_INSPECTION_CACHE_BYTES,
            ))
        })
    })
}

fn is_ancestor(
    git_dir: &Path,
    objects: &gix_odb::Handle,
    old_oid: &str,
    new_oid: &str,
) -> Result<Option<bool>> {
    if has_direct_parent(objects, old_oid, new_oid) {
        return Ok(Some(true));
    }

    let output = crab_git::raw_object_command(git_dir)
        .args(["merge-base", "--is-ancestor", old_oid, new_oid])
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .output()?;
    match output.status.code() {
        Some(0) => Ok(Some(true)),
        Some(1) => Ok(Some(false)),
        _ => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            if super::push::is_missing_object_error(&stderr) {
                return Ok(None);
            }
            Err(CrabError::Internal(format!(
                "git merge-base could not prove ancestry: {}",
                stderr.trim()
            )))
        }
    }
}

// A direct parent edge proves fast-forward without scanning prior history.
// Both checks use the same physical history as packing and visibility; a local
// replacement or graft must not turn a divergent update into a fast-forward.
fn has_direct_parent(objects: &gix_odb::Handle, old_oid: &str, new_oid: &str) -> bool {
    let (Ok(old_oid), Ok(new_oid)) = (
        gix_hash::ObjectId::from_hex(old_oid.as_bytes()),
        gix_hash::ObjectId::from_hex(new_oid.as_bytes()),
    ) else {
        return false;
    };
    // Read physical objects directly: no replacement refs, grafts, shallow
    // boundary or lazy fetch may manufacture the edge used by admission.
    let mut buffer = Vec::new();
    let Ok(Some(parent)) = objects.try_find(&old_oid, &mut buffer) else {
        return false;
    };
    if parent.kind != gix_object::Kind::Commit
        || parent.verify_checksum(&old_oid).is_err()
        || gix_object::CommitRef::from_bytes(parent.data, gix_hash::Kind::Sha1).is_err()
    {
        return false;
    }
    let Ok(Some(child)) = objects.try_find(&new_oid, &mut buffer) else {
        return false;
    };
    if child.kind != gix_object::Kind::Commit || child.verify_checksum(&new_oid).is_err() {
        return false;
    }
    gix_object::CommitRef::from_bytes(child.data, gix_hash::Kind::Sha1)
        .is_ok_and(|commit| commit.parents().any(|parent| parent == old_oid))
}

fn validate_candidate_namespace(
    base_refs: &BTreeMap<String, String>,
    edits: &[crab_metadata::capsule_protocol::CapsuleRefEdit],
) -> std::result::Result<(), crab_git::refname::RefNamespaceError> {
    let mut refs = base_refs.clone();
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
    crab_git::refname::validate_ref_namespace(refs.keys().map(String::as_str))
}

async fn prepare_git_packs(
    git_dir: &Path,
    remote_refs: &BTreeMap<String, String>,
    excluded_tips: Option<&[String]>,
    updates: &[RefUpdate],
    max_input_size: u64,
    literals: &BTreeMap<String, u64>,
) -> Result<PreparedGitPush> {
    if updates.is_empty() {
        return Ok(PreparedGitPush::default());
    }
    let pack_is_exact_visibility_delta = if let Some(tips) = excluded_tips
        && let [update] = updates
        && !update.force
        && let Some(old_sha) = update.old_sha.as_ref()
        && remote_refs.get(&update.ref_name) == Some(old_sha)
    {
        tips.contains(old_sha) && tips.iter().all(|tip| tip == old_sha)
    } else {
        false
    };
    let exclusions = excluded_tips.map(RemotePackExclusions::RefTips);
    let generated = generate_push_pack_files_with_exclusions(
        updates,
        exclusions,
        &PushPackConfig {
            thin_packs: false,
            max_input_size,
            git_dir: Some(git_dir.to_owned()),
        },
    )
    .await?;
    prepare_generated_git_packs(
        git_dir,
        generated,
        max_input_size,
        pack_is_exact_visibility_delta,
        literals,
    )
    .await
}

#[derive(Default)]
struct PreparedGitPush {
    packs: Vec<crab_metadata::capsule_protocol::CapsuleGitPack>,
    pointers: Vec<crab_types::pointer::Pointer>,
    /// Exact new-ref object set only when pack exclusions equal its prior tip.
    visibility_objects: Option<Vec<gix_hash::ObjectId>>,
    /// An exact validated ref delta has no nonempty LFS pointer blobs.
    lfs_delta_empty: bool,
}

async fn prepare_generated_git_packs(
    git_dir: &Path,
    generated: Vec<crate::git::pack::PackedFileData>,
    max_input_size: u64,
    exact_ref_delta: bool,
    literals: &BTreeMap<String, u64>,
) -> Result<PreparedGitPush> {
    let evidence_dir = Arc::new(
        tempfile::Builder::new()
            .prefix(".crab-v2-push-evidence-")
            .tempdir_in(git_dir.join("objects"))?,
    );
    let mut packs = Vec::with_capacity(generated.len());
    let mut pointers = Vec::new();
    let mut visibility_objects = exact_ref_delta.then(Vec::new);
    let mut lfs_delta_empty = exact_ref_delta;
    let max_visibility_objects =
        crab_metadata::git_visibility::MAX_SYNCHRONOUS_GIT_VISIBILITY_OBJECTS as usize;
    for generated in generated {
        let generated = Arc::new(generated);
        if generated.object_count == 0 {
            continue;
        }
        let directory = Arc::clone(&evidence_dir);
        let installed =
            install_generated_pack_file(directory, Arc::clone(&generated), max_input_size).await?;
        let mut locations = crab_git::pack_locator::PackLocationIter::open(
            &installed.idx_path,
            &installed.rev_path,
            generated.pack_size,
        )
        .map_err(crab_git::pack::PackError::from)?;
        if locations.object_count() != generated.object_count
            || locations.pack_checksum().to_string() != installed.git_sha1
        {
            return Err(CrabError::CorruptObject {
                path: generated.pack_path.display().to_string(),
                reason: "generated pack identity disagrees with its verified locator".to_owned(),
            });
        }
        let entries = locations
            .by_ref()
            .map(|location| location.map(|location| (location.oid, location.pack_offset)))
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(crab_git::pack::PackError::from)?;
        if visibility_objects.as_ref().is_some_and(|objects| {
            objects.len().saturating_add(entries.len()) > max_visibility_objects
        }) {
            visibility_objects = None;
        }
        if let Some(objects) = &mut visibility_objects {
            objects.extend(entries.iter().map(|(oid, _)| *oid));
        }
        let inventory = inspect_generated_objects(&installed, &entries, literals)?;
        lfs_delta_empty &= !inventory.has_lfs_objects;
        pointers.extend(inventory.pointers);
        let checksum =
            gix_hash::ObjectId::from_hex(installed.git_sha1.as_bytes()).map_err(|error| {
                CrabError::Internal(format!("generated pack checksum is invalid: {error}"))
            })?;
        let locator = crab_git::pack_locator::encode_pack_kind_metadata(checksum, &inventory.kinds)
            .map_err(crab_git::pack::PackError::from)?;
        packs.push(crab_metadata::capsule_protocol::CapsuleGitPack::new(
            Bytes::from(std::fs::read(
                generated.pack_path.as_ref() as &std::path::Path
            )?),
            Bytes::from(std::fs::read(&installed.idx_path)?),
            Bytes::from(std::fs::read(&installed.rev_path)?),
            Bytes::from(locator),
            installed.git_sha1,
            generated.object_count,
        )?);
    }
    pointers.sort_by_key(|pointer| (pointer.file_hash, pointer.size));
    pointers.dedup_by_key(|pointer| (pointer.file_hash, pointer.size));
    Ok(PreparedGitPush {
        packs,
        pointers,
        visibility_objects,
        lfs_delta_empty,
    })
}

/// Remote tips bounding the pushed pack, or `None` when the full graph is sent.
fn pack_exclusions(
    objects: &gix_odb::Handle,
    remote_refs: &BTreeMap<String, String>,
    force_full_graph: bool,
) -> Option<Vec<String>> {
    if force_full_graph {
        return None;
    }
    Some(
        remote_refs
            .values()
            .filter_map(|oid| gix_hash::ObjectId::from_hex(oid.as_bytes()).ok())
            .filter(|oid| objects.exists(oid))
            .map(|oid| oid.to_string())
            .collect(),
    )
}

#[derive(Default)]
struct GeneratedObjectInventory {
    kinds: Vec<gix_object::Kind>,
    pointers: Vec<crab_types::pointer::Pointer>,
    has_lfs_objects: bool,
}

/// Decoding stops scaling past this many threads on large histories.
const GENERATED_INSPECTION_THREADS: usize = 8;
/// Offset-ordered decoding resolves most deltas from the objects decoded just
/// before them, so a larger delta-base cache does not make inspection faster.
const GENERATED_INSPECTION_CACHE_BYTES: usize = 4 * 1024 * 1024;

// Native index-pack verified every object identity in the generated pack, so
// decoding that pack checks exactly the bytes the push publishes without
// hashing them again. Commits, trees and tags must pass the object rules
// receive and import apply; small blobs may be pointers. Larger blobs have no
// rule and are not read. `entries` is in pack-offset order, the locator order.
fn inspect_generated_objects(
    installed: &crab_git::pack::InstalledPack,
    entries: &[(gix_hash::ObjectId, u64)],
    literals: &BTreeMap<String, u64>,
) -> Result<GeneratedObjectInventory> {
    let open_error = |error: &dyn std::fmt::Display| {
        CrabError::Internal(format!("failed to open generated pack: {error}"))
    };
    let pack = gix_pack::Bundle {
        pack: gix_pack::data::File::at(&installed.pack_path, gix_hash::Kind::Sha1)
            .map_err(|error| open_error(&error))?
            .with_alloc_limit_bytes(Some(LOCAL_OBJECT_ALLOCATION_BYTES)),
        index: gix_pack::index::File::at(&installed.idx_path, gix_hash::Kind::Sha1)
            .map_err(|error| open_error(&error))?,
    };
    let threads = std::thread::available_parallelism()
        .map_or(1, std::num::NonZeroUsize::get)
        .min(GENERATED_INSPECTION_THREADS);
    let parts = std::thread::scope(|scope| {
        entries
            .chunks(entries.len().div_ceil(threads).max(1))
            .map(|part| scope.spawn(|| inspect_generated_part(&pack, part, literals)))
            .collect::<Vec<_>>()
            .into_iter()
            .map(|part| {
                part.join().map_err(|_| {
                    CrabError::Internal("generated object inspection panicked".to_owned())
                })?
            })
            .collect::<Result<Vec<_>>>()
    })?;
    let mut inventory = GeneratedObjectInventory {
        kinds: Vec::with_capacity(entries.len()),
        ..Default::default()
    };
    for part in parts {
        inventory.kinds.extend(part.kinds);
        inventory.pointers.extend(part.pointers);
        inventory.has_lfs_objects |= part.has_lfs_objects;
    }
    Ok(inventory)
}

fn inspect_generated_part(
    pack: &gix_pack::Bundle,
    entries: &[(gix_hash::ObjectId, u64)],
    literals: &BTreeMap<String, u64>,
) -> Result<GeneratedObjectInventory> {
    let pointer_limit = crab_types::pointer::MAX_POINTER_SIZE
        .max(crab_git::lfs_pointer::MAX_LFS_POINTER_SIZE) as u64;
    // Generated packs are not thin, so every delta base is in this pack.
    let base = |oid: &gix_hash::oid| {
        let index = pack.index.lookup(oid)?;
        pack.pack.entry(pack.index.pack_offset_at_index(index)).ok()
    };
    let mut inflate = gix_features::zlib::Inflate::default();
    let mut cache =
        gix_pack::cache::lru::MemoryCappedHashmap::new(GENERATED_INSPECTION_CACHE_BYTES);
    let mut buffer = Vec::new();
    let mut inventory = GeneratedObjectInventory {
        kinds: Vec::with_capacity(entries.len()),
        ..Default::default()
    };
    for (oid, offset) in entries {
        let read_error = |error: &dyn std::fmt::Display| {
            CrabError::Internal(format!(
                "failed to read generated Git object {oid}: {error}"
            ))
        };
        let entry = pack
            .pack
            .entry(*offset)
            .map_err(|error| read_error(&error))?;
        let header = pack
            .pack
            .decode_header(entry.clone(), &mut inflate, &|oid| {
                base(oid).map(gix_pack::data::decode::header::ResolvedBase::InPack)
            })
            .map_err(|error| read_error(&error))?;
        inventory.kinds.push(header.kind);
        if header.kind == gix_object::Kind::Blob && header.object_size > pointer_limit {
            continue;
        }
        let kind = pack
            .pack
            .decode_entry(
                entry,
                &mut buffer,
                &mut inflate,
                &|oid, _| base(oid).map(gix_pack::data::decode::entry::ResolvedBase::InPack),
                &mut cache,
            )
            .map_err(|error| read_error(&error))?
            .kind;
        let pointer =
            crab_git::receive_plan::check_object(*oid, kind, &buffer).map_err(|error| {
                CrabError::PushMalformedObject {
                    oid: oid.to_string(),
                    kind: kind.to_string(),
                    detail: error_chain(&error),
                }
            })?;
        match pointer {
            crab_git::PointerKind::Crab(pointer) => match literals.get(&oid.to_string()) {
                Some(length) if *length != buffer.len() as u64 => {
                    return Err(CrabError::CorruptObject {
                        path: oid.to_string(),
                        reason: "literal Git blob length differs from authenticated catalog"
                            .to_owned(),
                    });
                }
                Some(_) => {}
                None => inventory.pointers.push(pointer),
            },
            crab_git::PointerKind::Lfs(pointer) => inventory.has_lfs_objects |= pointer.size > 0,
            crab_git::PointerKind::NotAPointer => {}
        }
    }
    Ok(inventory)
}

#[derive(Debug, thiserror::Error)]
#[error("local Git object exceeds the native candidate probe bound")]
struct OversizedProbeObject;

// Only a fully verified cut of the prior history can replace rev-list.
// Speculative reads stay bounded even when a merge has many parents.
fn direct_commit_range(
    database: &gix_odb::Handle,
    tip: &str,
    excluded: &str,
    buffer: &mut Vec<u8>,
) -> Option<Vec<gix_hash::ObjectId>> {
    use gix_hash::ObjectId;

    let tip = ObjectId::from_hex(tip.as_bytes()).ok()?;
    let base = ObjectId::from_hex(excluded.as_bytes()).ok()?;
    let mut parents = |oid: ObjectId| {
        if oid != tip && database.try_header(&oid).ok()??.size > 64 * 1024 {
            return None;
        }
        let object = database.try_find(&oid, buffer).ok()??;
        if object.kind != gix_object::Kind::Commit || object.verify_checksum(&oid).is_err() {
            return None;
        }
        let commit = gix_object::CommitRef::from_bytes(object.data, gix_hash::Kind::Sha1).ok()?;
        let mut parents = commit.parents();
        let first = parents.next()?;
        let second = parents.next();
        parents.next().is_none().then_some((first, second))
    };
    let (first, side) = parents(tip)?;
    if side.is_some() && first != base {
        return None;
    }
    let mut commits = vec![tip];
    let mut next = side.unwrap_or(first);
    if next == base {
        return Some(commits);
    }
    // Everything before the first merge on this spine has just one parent.
    // Older first parents can prove exclusions, but cannot enter the result.
    let mut linear = true;
    let mut spine = Vec::new();
    for _ in 0..16 {
        spine.push(next);
        let Some((parent, other)) = parents(next) else {
            break;
        };
        linear &= other.is_none();
        if linear {
            commits.push(next);
        }
        next = parent;
        if next == base && linear {
            return Some(commits);
        }
        if !linear && side.is_none() {
            return None;
        }
    }
    side?;
    // Follow BOTH parents of every old merge until every path meets the
    // spine. An earlier intersection can exclude a previously merged side tip.
    // Any unproven edge or a fork past the linear prefix requires Git.
    let mut pending = vec![base];
    let mut seen = BTreeSet::new();
    let mut fork = spine.len();
    while let Some(oid) = pending.pop() {
        if let Some(position) = spine.iter().position(|id| *id == oid) {
            fork = fork.min(position);
        } else if seen.insert(oid) {
            if seen.len() > 16 {
                return None;
            }
            let (parent, other) = parents(oid)?;
            pending.push(parent);
            pending.extend(other);
        }
    }
    if fork >= commits.len() {
        return None;
    }
    commits.truncate(fork + 1);
    Some(commits)
}

// Literal evidence classifies native-pointer-shaped blobs. A pack bounded by
// `excluded` carries only blobs at occurrences its new commits introduce, so
// their absence skips catalog capture. Larger or incomplete histories still use
// complete captured catalog authority. The caller excludes canonical shallow
// histories before starting this probe.
fn incoming_native_candidates(
    git_dir: &Path,
    database: &gix_odb::Handle,
    updates: &[RefUpdate],
    excluded: &[String],
    cancel: &CancellationToken,
    objects: &mut Option<small_pack::Objects>,
) -> Result<Option<BTreeMap<String, u64>>> {
    if updates.is_empty() {
        return Ok(Some(BTreeMap::new()));
    }
    let maximum =
        usize::try_from(crab_metadata::git_visibility::MAX_SYNCHRONOUS_GIT_VISIBILITY_OBJECTS)
            .map_err(|_| {
                CrabError::Internal("Git visibility limit does not fit usize".to_owned())
            })?;
    let mut buffer = Vec::new();
    if !matches!((updates, excluded), ([update], [base])
        if !update.force && update.old_sha.as_ref() == Some(base)
            && update.ref_name.starts_with("refs/heads/"))
    {
        *objects = None;
    }
    let commits = if let ([update], [excluded]) = (updates, excluded)
        && let Some(commits) = direct_commit_range(database, &update.new_sha, excluded, &mut buffer)
    {
        commits
    } else {
        // Walk every incoming commit, including side parents. First-parent
        // differences alone at the merge tip can omit entire side trees.
        // A tag naming a tree or blob does not peel to a commit; Git's refusal
        // sends that push to catalog capture, as it has no first parent to compare.
        let revisions = updates
            .iter()
            .map(|update| format!("{}^{{commit}}", update.new_sha))
            .chain(excluded.iter().map(|tip| format!("^{tip}")))
            .collect::<Vec<_>>();
        let Some(commits) = super::push::list_revisions(git_dir, &[], &revisions, maximum)? else {
            return Ok(None);
        };
        commits
            .iter()
            .map(|oid| gix_hash::ObjectId::from_hex(oid.as_bytes()).map_err(std::io::Error::other))
            .collect::<std::io::Result<Vec<_>>>()?
    };
    // A single valid object can exhaust the per-object budget. Allow room
    // for its surrounding trees and commits without increasing allocations.
    let read_budget = if objects.is_some() {
        128 * 1024 * 1024
    } else {
        LOCAL_OBJECT_ALLOCATION_BYTES as u64
    };
    let introduced = crab_git::pointer_intent::visit_introduced_objects(
        &commits,
        crab_git::receive_plan::GraphLimits {
            max_ref_updates: updates.len(),
            max_graph_steps: maximum,
            max_object_bytes: LOCAL_OBJECT_ALLOCATION_BYTES,
            max_read_bytes: read_budget,
        },
        &mut |oid| {
            // local_objects bounds both loose and packed decoding. Walking
            // the delta chain for a header first duplicates work on every hit.
            // Only classify oversized objects for catalog fallback on failure.
            let object = match database.try_find(oid, &mut buffer) {
                Ok(Some(object)) => object,
                Ok(None) => return Ok(None),
                Err(error) => {
                    if let Ok(Some(header)) = database.try_header(oid)
                        && header.size > LOCAL_OBJECT_ALLOCATION_BYTES as u64
                    {
                        return Err(Box::new(OversizedProbeObject));
                    }
                    return Err(error);
                }
            };
            // A header alone cannot prove absence: corrupt trees can hide a
            // retained literal, and corrupt blobs can fake a large size.
            object.verify_checksum(oid)?;
            Ok(Some(crab_git::incoming_pack::BaseObject {
                kind: object.kind,
                data: object.data.to_vec(),
            }))
        },
        || cancel.is_cancelled(),
        |oid, object| {
            if let Some(pack) = objects
                && !pack.insert(oid, object)
            {
                *objects = None;
            }
        },
    );
    match introduced {
        Ok(pointers) => Ok(Some(
            pointers
                .into_iter()
                .map(|(oid, size)| (oid.to_string(), size))
                .collect(),
        )),
        Err(
            crab_git::pointer_intent::IntentError::Limit(_)
            | crab_git::pointer_intent::IntentError::Missing(_),
        ) => Ok(None),
        Err(crab_git::pointer_intent::IntentError::Source { source, .. })
            if source.is::<OversizedProbeObject>() =>
        {
            Ok(None)
        }
        Err(crab_git::pointer_intent::IntentError::Cancelled) => Err(CrabError::Cancelled),
        Err(error) => Err(std::io::Error::other(error).into()),
    }
}

fn verify_literal_intent(
    git_dir: &Path,
    updates: &[RefUpdate],
    literals: &BTreeMap<String, u64>,
    admitted: &BTreeSet<gix_hash::ObjectId>,
    maximum_bytes: u64,
    cancel: &CancellationToken,
) -> Result<()> {
    if literals.is_empty() {
        return Ok(());
    }
    let roots = updates
        .iter()
        .map(|update| &update.new_sha)
        .map(|oid| gix_hash::ObjectId::from_hex(oid.as_bytes()).map_err(std::io::Error::other))
        .collect::<std::io::Result<Vec<_>>>()?;
    let candidates = literals
        .keys()
        .map(|oid| gix_hash::ObjectId::from_hex(oid.as_bytes()).map_err(std::io::Error::other))
        .collect::<std::io::Result<BTreeSet<_>>>()?;
    let objects = gix_odb::at_opts(
        git_dir.join("objects"),
        [],
        gix_odb::store::init::Options {
            alloc_limit_bytes: Some(LOCAL_OBJECT_ALLOCATION_BYTES),
            ..Default::default()
        },
    )
    .map_err(std::io::Error::other)?;
    let verified = std::cell::Cell::new(None);
    let managed = crab_git::pointer_intent::managed_blobs(
        &roots,
        &candidates,
        crab_git::receive_plan::GraphLimits {
            max_ref_updates: 100_000,
            max_graph_steps: 100_000_000,
            max_object_bytes: LOCAL_OBJECT_ALLOCATION_BYTES,
            max_read_bytes: if maximum_bytes == 0 {
                64 * 1024 * 1024 * 1024
            } else {
                maximum_bytes
            },
        },
        &mut |oid| {
            let mut buffer = Vec::new();
            let Some(object) = objects.try_find(oid, &mut buffer)? else {
                return Ok(None);
            };
            object.verify_checksum(oid)?;
            verified.set(Some((*oid, object.kind)));
            Ok(Some(crab_git::incoming_pack::BaseObject {
                kind: object.kind,
                data: object.data.to_vec(),
            }))
        },
        // A shallow marker only nominates a boundary. Check its actual local
        // kind/checksum before reusing captured complete history; new trees and
        // attributes must still inspect every retained literal occurrence.
        &mut |oid, kind| {
            Ok(kind == gix_object::Kind::Commit
                && verified.get() == Some((*oid, kind))
                && admitted.contains(oid))
        },
        || cancel.is_cancelled(),
    )
    .map_err(std::io::Error::other)?;
    if !managed.is_empty() {
        return Err(CrabError::Protocol(
            "literal Git blob cannot be reused as managed native content".to_owned(),
        ));
    }
    Ok(())
}

fn error_chain(error: &dyn std::error::Error) -> String {
    let mut detail = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        detail.push_str(": ");
        detail.push_str(&cause.to_string());
        source = cause.source();
    }
    detail
}

#[cfg(test)]
#[expect(clippy::unwrap_used, clippy::expect_used, reason = "test assertions")]
mod tests;
