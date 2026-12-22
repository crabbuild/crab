//! Protocol-v2 protected-push candidate verification.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use crab_auth::PushRefUpdate;
use crab_coordination::write_coordinator::{CommitOutcome, CoordinatedRefUpdate};
use crab_metadata::capsule_protocol::{Capsule, CapsuleRun, CapsuleSection, CapsuleSectionKind};

use super::capsule_dependencies::{
    DependencyCopy, promote_dependency_copies, select_pointer_catalog, source_pointer_delta,
    verify_pointer_dependencies,
};
use super::git_workspace::{materialize_capsule_source_push, verify_capsule_git_candidate};
use super::workflow::check_receive_cancelled;
use super::{
    ActiveActiveReceiveConfig, ProtectedCapsulePushPlan, PushPrepareRecord, ReceiveContext,
    active_active_coordinator_registration, conflict, invalid, promote_staged_writes,
    read_verified_staged_object, validate_protected_capsule_plan_shape,
};
use crate::error::Result;

const MAX_PROTECTED_CAPSULE_BYTES: u64 = 2 * 1024 * 1024 * 1024;

pub(super) struct VerifiedCapsuleCandidate {
    pub prepare: PushPrepareRecord,
    pub changed_paths: Vec<String>,
    pub staged_bytes: u64,
    pub replication_objects: Vec<String>,
    pub publication: Capsule,
    dependency_copies: Vec<DependencyCopy>,
    origins: HashMap<crab_xet::hash::MerkleHash, crab_metadata::receipts::OriginReceipt>,
}

pub(super) async fn commit_capsule_candidate(
    ctx: &ReceiveContext,
    plan: &ProtectedCapsulePushPlan,
    active_active: Option<&ActiveActiveReceiveConfig>,
    replication_objects: &[String],
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<Option<CommitOutcome>> {
    check_receive_cancelled(cancel)?;
    let base = crab_metadata::capsule_protocol::load_root(ctx.router()).await?;
    let root = base.record().root();
    root.require_current_format()?;
    let heads = crab_metadata::capsule_protocol::RefHeadSnapshot::capture_for_advertisement(
        ctx.router(),
        root,
    )
    .await?;
    let view =
        crab_metadata::capsule_protocol::materialize_ref_tips(root, heads.heads(), heads.active())?;
    if plan.ref_updates.iter().all(|update| {
        view.refs.get(&update.ref_name) == Some(&update.new_oid)
            && view.transactions.get(&update.ref_name) == Some(&plan.transaction_id)
    }) {
        let Some(active_active) = active_active else {
            return Ok(None);
        };
        let run = read_candidate_run(ctx, plan).await?;
        let capsule = run
            .capsules()
            .first()
            .ok_or_else(|| invalid("protected capsule run is empty"))?;
        let transaction = capsule.transaction()?;
        let descriptor = visible_descriptor(&heads, &transaction)?;
        return commit_active_active_candidate(
            ctx.router(),
            ctx.repo_prefix(),
            active_active,
            descriptor,
            &transaction,
            replication_objects,
            None,
            cancel,
        )
        .await
        .map(Some);
    }
    let verified = verify_capsule_candidate(ctx, plan).await?;
    if verified.replication_objects != replication_objects {
        return Err(conflict(
            "capsule dependency closure changed after protected verification",
        ));
    }
    let capsule = verified.publication;
    let transaction = capsule.transaction()?;
    if capsule_is_visible(&view.refs, &view.transactions, &transaction) {
        let Some(active_active) = active_active else {
            return Ok(None);
        };
        let descriptor = visible_descriptor(&heads, &transaction)?;
        return commit_active_active_candidate(
            ctx.router(),
            ctx.repo_prefix(),
            active_active,
            descriptor,
            &transaction,
            replication_objects,
            None,
            cancel,
        )
        .await
        .map(Some);
    }

    let mut origins = verified.origins;
    let mut other_objects = Vec::new();
    for object in &plan.staged_objects {
        if crab_storage::content_hash_from_path(&object.canonical_key, "xorbs").is_some() {
            let bytes = read_verified_staged_object(ctx.store(), object).await?;
            let origin = super::capsule_dependencies::promote_xorb_origin(
                ctx.store(),
                &object.canonical_key,
                bytes,
            )
            .await?;
            origins.insert(
                crab_xet::hash::MerkleHash::from(origin.content_hash),
                origin,
            );
        } else {
            other_objects.push(object.clone());
        }
    }
    promote_staged_writes(ctx.store(), &other_objects).await?;
    origins.extend(promote_dependency_copies(ctx, &verified.dependency_copies).await?);
    let delta = capsule.pointer_catalog_delta()?.unwrap_or_default();
    if !delta.is_empty() {
        crab_metadata::ref_registry::union_register_repo_shards(
            ctx.store(),
            ctx.router(),
            delta.shards().keys().cloned().collect(),
        )
        .await?;
    }
    let ref_names = transaction
        .edits()
        .iter()
        .map(|edit| edit.ref_name().to_owned())
        .collect::<Vec<_>>();
    let changes_namespace = transaction
        .edits()
        .iter()
        .any(|edit| edit.expected_old().is_none() != edit.new_oid().is_none());
    drop(heads);
    let result = if changes_namespace {
        let layout = ctx.router().clone();
        let repo_prefix = ctx.repo_prefix().to_owned();
        let active_active = active_active.cloned();
        let replication_objects = replication_objects.to_vec();
        crab_write::with_ref_namespaces(
            ctx.store(),
            ctx.router(),
            &ref_names,
            crab_coordination::DEFAULT_PUSH_LOCK_TTL,
            cancel,
            |scoped| async move {
                if scoped.is_cancelled() {
                    return Err(crate::error::AuthServerError::from(
                        crab_write::WriteError::Cancelled,
                    ));
                }
                crab_write::capsule_protocol::validate_ref_namespace(
                    &layout,
                    base.record().root(),
                    transaction.edits(),
                )
                .await?;
                publish_verified_candidate(
                    &layout,
                    &repo_prefix,
                    base,
                    &transaction,
                    capsule,
                    active_active.as_ref(),
                    &replication_objects,
                    &scoped,
                )
                .await
            },
        )
        .await
    } else {
        publish_verified_candidate(
            ctx.router(),
            ctx.repo_prefix(),
            base,
            &transaction,
            capsule,
            active_active,
            replication_objects,
            cancel,
        )
        .await
    };
    if result.is_ok()
        && let Err(error) = crab_metadata::capsule_protocol::write_capsule_chunk_candidates(
            ctx.router(),
            &delta,
            &origins,
            &|| cancel.is_cancelled(),
        )
        .await
    {
        tracing::warn!(%error, "capsule committed; chunk candidate index needs repair");
    }
    result
}

async fn publish_verified_candidate(
    layout: &crab_storage::StoreLayout<crab_storage::Store>,
    repo_prefix: &str,
    base: crab_metadata::capsule_protocol::RootSnapshot,
    transaction: &crab_metadata::capsule_protocol::CapsuleTransaction,
    capsule: Capsule,
    active_active: Option<&ActiveActiveReceiveConfig>,
    replication_objects: &[String],
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<Option<CommitOutcome>> {
    check_receive_cancelled(cancel)?;
    let Some(active_active) = active_active else {
        let prepared =
            crab_write::capsule_protocol::prepare_publication(layout, base, transaction, capsule)
                .await?;
        // Immutable preparation may outlive fence/namespace renewal. Check
        // again before visibility, then await its exact commit outcome.
        check_receive_cancelled(cancel)?;
        crab_write::capsule_protocol::publish_prepared(layout, prepared).await?;
        return Ok(None);
    };
    let prepared = crab_write::capsule_protocol::prepare_coordinated_publication(
        layout,
        base,
        transaction,
        capsule,
    )
    .await?;
    let descriptor = prepared.descriptor().clone();
    commit_active_active_candidate(
        layout,
        repo_prefix,
        active_active,
        descriptor,
        transaction,
        replication_objects,
        Some(prepared),
        cancel,
    )
    .await
    .map(Some)
}

async fn commit_active_active_candidate(
    layout: &crab_storage::StoreLayout<crab_storage::Store>,
    repo_prefix: &str,
    active_active: &ActiveActiveReceiveConfig,
    descriptor: crab_coordination::write_coordinator::CoordinatedCapsulePublication,
    transaction: &crab_metadata::capsule_protocol::CapsuleTransaction,
    replication_objects: &[String],
    prepared: Option<crab_write::capsule_protocol::CoordinatedPreparedCapsulePublication>,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<CommitOutcome> {
    let refs = transaction
        .edits()
        .iter()
        .map(|edit| CoordinatedRefUpdate {
            name: edit.ref_name().to_owned(),
            expected: edit.expected_old().map(str::to_owned),
            new: edit.new_oid().map(str::to_owned),
        })
        .collect::<Vec<_>>();
    let mut uploaded_objects = replication_objects.iter().cloned().collect::<BTreeSet<_>>();
    uploaded_objects.insert(layout.capsule_path(&descriptor.run_hash).to_string());
    let plan = crab_coordination::active_active::plan_active_active_capsule_push(
        &active_active.replication,
        Some(&active_active.writer),
        descriptor,
        refs,
        uploaded_objects.into_iter().collect(),
    )?;
    let registration = active_active_coordinator_registration(&active_active.replication)?;
    crab_metadata::ref_registry::register_active_active_coordinator_for_repo(
        layout.store(),
        layout,
        registration,
    )
    .await?;
    let coordinator = crab_coordination::active_active_write_coordinator_for_repo(
        &active_active.replication,
        repo_prefix,
    )
    .await?;
    check_receive_cancelled(cancel)?;
    let mut outcome = crab_coordination::write_coordinator::commit_uploaded_push_refs(
        coordinator.as_ref(),
        plan.request.clone(),
    )
    .await?;
    let materialized = match prepared {
        Some(prepared) => {
            match crab_write::capsule_protocol::materialize_coordinated_publication(
                layout, prepared,
            )
            .await
            {
                Ok(_) => true,
                Err(error) => {
                    tracing::warn!(
                        %error,
                        operation_id = %outcome.operation_id,
                        "protected capsule coordinator commit succeeded; local materialization requires repair"
                    );
                    false
                }
            }
        }
        None => true,
    };
    if materialized {
        match coordinator
            .mark_region_materialized(&outcome.operation_id, &plan.request.region)
            .await
        {
            Ok(state) => outcome.state = state,
            Err(error) => tracing::warn!(
                %error,
                operation_id = %outcome.operation_id,
                "protected capsule materialization acknowledgement requires repair"
            ),
        }
    }
    Ok(outcome)
}

// A retry must submit the original coordinated decision. The staged leaf
// lacks the predecessor page that the origin bound into its final run.
fn visible_descriptor(
    heads: &crab_metadata::capsule_protocol::RefHeadSnapshot,
    transaction: &crab_metadata::capsule_protocol::CapsuleTransaction,
) -> Result<crab_coordination::write_coordinator::CoordinatedCapsulePublication> {
    let id = transaction.id()?;
    let mut visible = None;
    for edit in transaction.edits() {
        let index = heads
            .heads()
            .binary_search_by_key(&edit.ref_name(), |head| head.ref_name())
            .map_err(|_| conflict("published ref head is absent"))?;
        let leaf = heads.heads()[index]
            .visible(heads.active())
            .frontier()
            .last()
            .filter(|leaf| leaf.transaction_ids().last() == Some(&id))
            .ok_or_else(|| conflict("published leaf transaction has changed"))?;
        if visible
            .replace(leaf)
            .is_some_and(|previous| previous != leaf)
        {
            return Err(conflict("published refs disagree on the transaction leaf"));
        }
    }
    let leaf = visible.ok_or_else(|| invalid("empty publication"))?;
    Ok(
        crab_write::capsule_protocol::coordinated_publication_descriptor(
            transaction.base_root_digest(),
            &id,
            leaf.hash(),
            leaf.size(),
        ),
    )
}

fn capsule_is_visible(
    refs: &BTreeMap<String, String>,
    visible_ref_transactions: &BTreeMap<String, String>,
    transaction: &crab_metadata::capsule_protocol::CapsuleTransaction,
) -> bool {
    let Ok(transaction_id) = transaction.id() else {
        return false;
    };
    transaction.edits().iter().all(|edit| {
        refs.get(edit.ref_name()).map(String::as_str) == edit.new_oid()
            && visible_ref_transactions.get(edit.ref_name()) == Some(&transaction_id)
    })
}

pub(super) async fn verify_capsule_candidate(
    ctx: &ReceiveContext,
    plan: &ProtectedCapsulePushPlan,
) -> Result<VerifiedCapsuleCandidate> {
    validate_protected_capsule_plan_shape(plan, ctx.repo_prefix(), ctx.push_id())?;
    let prepare = ctx.read_prepare_record().await?;
    if prepare.schema_version != 1 {
        return Err(conflict(
            "capsule push-plan does not match the prepared repository protocol",
        ));
    }
    if prepare.view_ref_updates != plan.ref_updates {
        return Err(conflict("staged ref updates do not match prepare record"));
    }
    let prepared_root = prepare
        .source_root_digest
        .as_deref()
        .ok_or_else(|| invalid("capsule prepare record is missing its root digest"))?;
    let source_root = crab_metadata::capsule_protocol::load_root(ctx.router()).await?;
    source_root.record().root().require_current_format()?;
    let source_view = crab_read::capsule_protocol::open_git_view_from_root(
        ctx.router(),
        source_root,
        crab_read::capsule_protocol::CapsuleReadLimits {
            max_capsule_bytes: MAX_PROTECTED_CAPSULE_BYTES,
            max_frontier_bytes: MAX_PROTECTED_CAPSULE_BYTES,
        },
    )
    .await?;
    if source_view.root().digest() != prepared_root {
        return Err(conflict("source capsule root changed since prepare"));
    }
    let run = read_candidate_run(ctx, plan).await?;
    if run.level() != 0 || run.capsules().len() != 1 {
        return Err(invalid(
            "protected capsule publication must contain one level-zero capsule",
        ));
    }
    let candidate = run
        .capsules()
        .first()
        .ok_or_else(|| invalid("protected capsule run is empty"))?;
    validate_capsule_transaction(plan, candidate)?;

    let candidate_delta = candidate.pointer_catalog_delta()?.unwrap_or_default();
    let (changed_paths, publication, replication_objects, dependency_copies, origins) =
        match prepare.view_scope.as_ref() {
            None => {
                if prepared_root != plan.base_root_digest {
                    return Err(conflict("capsule base root differs from prepare record"));
                }
                let (changed_paths, mut pointers) = verify_capsule_git_candidate(
                    ctx.router(),
                    &source_view,
                    candidate,
                    &plan.ref_updates,
                    MAX_PROTECTED_CAPSULE_BYTES,
                )
                .await?;
                let mut catalog = select_pointer_catalog(
                    &source_view,
                    ctx.router(),
                    &mut pointers,
                    &candidate_delta,
                    MAX_PROTECTED_CAPSULE_BYTES,
                )
                .await?;
                catalog.apply(&candidate_delta)?;
                let (objects, copies, origins) =
                    verify_pointer_dependencies(ctx, plan, &catalog, &pointers, None).await?;
                (changed_paths, candidate.clone(), objects, copies, origins)
            }
            Some(scope) => {
                let filtered_router = crab_storage::StoreLayout::with_global_prefix(
                    ctx.store().clone(),
                    scope.repo_prefix.clone(),
                    scope.global_prefix.clone(),
                );
                let filtered_root =
                    crab_metadata::capsule_protocol::load_root(&filtered_router).await?;
                let filtered_view = crab_read::capsule_protocol::open_git_view_from_root(
                    &filtered_router,
                    filtered_root,
                    crab_read::capsule_protocol::CapsuleReadLimits {
                        max_capsule_bytes: MAX_PROTECTED_CAPSULE_BYTES,
                        max_frontier_bytes: MAX_PROTECTED_CAPSULE_BYTES,
                    },
                )
                .await?;
                if filtered_view.root().digest() != plan.base_root_digest {
                    return Err(conflict("filtered capsule root changed since prepare"));
                }
                validate_ref_heads(&prepare.view_ref_updates, filtered_view.refs())?;
                let mut materialized = materialize_capsule_source_push(
                    ctx.router(),
                    &source_view,
                    &filtered_view,
                    &filtered_router,
                    candidate,
                    &plan.ref_updates,
                    &prepare.source_ref_updates,
                    MAX_PROTECTED_CAPSULE_BYTES,
                )
                .await?;
                // Source and filtered captures have different authority and namespaces.
                // Select each independently; source-first file policy is applied below.
                let candidate_oids = materialized
                    .candidate_pointers
                    .verified_native()?
                    .into_keys()
                    .collect();
                let mut candidate_catalog = select_pointer_catalog(
                    &filtered_view,
                    &filtered_router,
                    &mut materialized.candidate_pointers,
                    &candidate_delta,
                    MAX_PROTECTED_CAPSULE_BYTES,
                )
                .await?;
                candidate_catalog.apply(&candidate_delta)?;
                let source_catalog = select_pointer_catalog(
                    &source_view,
                    ctx.router(),
                    &mut materialized.pointers,
                    &candidate_catalog,
                    MAX_PROTECTED_CAPSULE_BYTES,
                )
                .await?;
                // Private literal evidence cannot erase native or ambiguous intent
                // verified under the filtered capture. Hidden private objects are
                // deliberately absent from the candidate's counterpart OID set.
                crab_git::pointer_intent::verify_literal_overlap(
                    source_catalog.literals(),
                    candidate_catalog.literals(),
                    &candidate_oids,
                )?;
                let delta = source_pointer_delta(
                    &source_catalog,
                    &candidate_catalog,
                    &candidate_delta,
                    &materialized.pointers,
                )?;
                let mut final_catalog = source_catalog;
                final_catalog.apply(&delta)?;
                let (objects, copies, origins) = verify_pointer_dependencies(
                    ctx,
                    plan,
                    &final_catalog,
                    &materialized.pointers,
                    Some(&filtered_router),
                )
                .await?;
                let mut sections = vec![CapsuleSection::new(
                    CapsuleSectionKind::VisibilityDelta,
                    materialized.visibility.encode()?,
                )];
                if !delta.is_empty() {
                    sections.push(CapsuleSection::new(
                        CapsuleSectionKind::CatalogDelta,
                        delta.encode_delta()?,
                    ));
                }
                let publication =
                    Capsule::build(&materialized.transaction, materialized.git_packs, sections)?;
                (
                    materialized.changed_paths,
                    publication,
                    objects,
                    copies,
                    origins,
                )
            }
        };
    let publication_transaction = publication.transaction()?;
    if !capsule_is_visible(
        source_view.refs(),
        source_view.visible_ref_transactions(),
        &publication_transaction,
    ) {
        validate_ref_heads(&prepare.source_ref_updates, source_view.refs())?;
    }
    let mut replication_objects = replication_objects;
    replication_objects.remove(ctx.router().capsule_path(&plan.run_hash).as_ref());
    // The coordinator adds the exact published run alongside these verified
    // dependencies. The staged candidate is never a replication source.
    let staged_bytes = plan
        .staged_objects
        .iter()
        .try_fold(0_u64, |total, object| total.checked_add(object.size))
        .ok_or_else(|| invalid("verified staged object bytes exceed the supported range"))?;
    Ok(VerifiedCapsuleCandidate {
        prepare,
        changed_paths,
        staged_bytes,
        replication_objects: replication_objects.into_iter().collect(),
        publication,
        dependency_copies,
        origins,
    })
}

async fn read_candidate_run(
    ctx: &ReceiveContext,
    plan: &ProtectedCapsulePushPlan,
) -> Result<CapsuleRun> {
    let canonical = ctx.router().capsule_path(&plan.run_hash);
    let bytes = match plan
        .staged_objects
        .iter()
        .find(|object| object.canonical_key == canonical.as_ref())
    {
        Some(object) => read_verified_staged_object(ctx.store(), object).await?,
        None => {
            ctx.store()
                .get_with_etag_bounded(&canonical, plan.run_size)
                .await?
                .0
        }
    };
    if bytes.len() as u64 != plan.run_size {
        return Err(invalid("capsule run size differs from push-plan"));
    }
    if blake3::hash(&bytes).to_hex().as_str() != plan.run_hash {
        return Err(invalid("capsule run hash differs from push-plan"));
    }
    let run = CapsuleRun::decode(bytes)?;
    if run.hash() != plan.run_hash {
        return Err(invalid(
            "decoded capsule run identity differs from push-plan",
        ));
    }
    Ok(run)
}

fn validate_ref_heads(updates: &[PushRefUpdate], current: &BTreeMap<String, String>) -> Result<()> {
    for update in updates {
        if current.get(&update.ref_name).map(String::as_str) != update.old_oid.as_deref() {
            return Err(conflict(format!(
                "source ref changed since prepare: {}",
                update.ref_name
            )));
        }
    }
    Ok(())
}

fn validate_capsule_transaction(plan: &ProtectedCapsulePushPlan, capsule: &Capsule) -> Result<()> {
    if capsule.base_root_digest() != plan.base_root_digest
        || capsule.transaction_id() != plan.transaction_id
    {
        return Err(invalid(
            "capsule identity differs from the protected push-plan",
        ));
    }
    let transaction = capsule.transaction()?;
    if transaction.base_root_digest() != plan.base_root_digest
        || transaction.id()? != plan.transaction_id
    {
        return Err(invalid(
            "capsule transaction differs from the protected push-plan",
        ));
    }
    let edits = transaction
        .edits()
        .iter()
        .map(|edit| {
            Ok((
                edit.ref_name().to_owned(),
                (
                    edit.expected_old().map(str::to_owned),
                    edit.new_oid().map(str::to_owned).ok_or_else(|| {
                        invalid("protected capsule does not support ref deletion")
                    })?,
                ),
            ))
        })
        .collect::<Result<BTreeMap<_, _>>>()?;
    let updates = plan
        .ref_updates
        .iter()
        .map(|update: &PushRefUpdate| {
            (
                update.ref_name.clone(),
                (update.old_oid.clone(), update.new_oid.clone()),
            )
        })
        .collect::<BTreeMap<_, _>>();
    if edits != updates {
        return Err(invalid(
            "capsule transaction ref edits differ from the protected push-plan",
        ));
    }
    Ok(())
}

#[cfg(test)]
#[path = "capsule_tests.rs"]
mod tests;
