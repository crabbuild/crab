//! Shared Crab Auth protected-push preparation.

use std::collections::{BTreeMap, BTreeSet};
use std::process::{Command, Stdio};
use std::sync::Arc;

use crab_auth::PushRefUpdate;
use crab_coordination::active_active::ActiveActiveReplicationConfig;
use tokio_util::sync::CancellationToken;

use crate::core::config::Config;
use crate::core::error::{CrabError, Result};
use crate::git::push::{ProtectedPushSession, PushCommitMetadata};
use crate::git::remote_helper::PushSpec;
use crate::git::url::CrabUrl;
use crate::storage::StoreLayout;
use crate::storage::store::Store;

pub(crate) struct PreparedProtectedPush {
    pub store: Store,
    pub session: ProtectedPushSession,
}

pub(crate) async fn finalize_capsule_push(
    session: &ProtectedPushSession,
    store: &Store,
    router: &StoreLayout,
    transaction: &crab_metadata::capsule_protocol::CapsuleTransaction,
    capsule: crab_metadata::capsule_protocol::Capsule,
    upload_concurrency: usize,
    cancel: &CancellationToken,
) -> Result<Option<PushCommitMetadata>> {
    crate::core::error::check_cancelled(cancel)?;
    let run = crab_write::capsule_protocol::capsule_leaf_run(capsule)?;
    let run_path = router.capsule_path(run.hash());
    store.put(&run_path, run.bytes().clone()).await?;
    let staged_objects = store.flush_staged_writes(upload_concurrency).await?;
    let plan = crab_remote::protected::ProtectedCapsulePushPlan {
        schema_version: crab_remote::protected::PROTECTED_CAPSULE_PUSH_PLAN_SCHEMA_VERSION,
        repo_prefix: router.repo_prefix().to_owned(),
        push_id: session.push_id.clone(),
        upload_prefix: session.upload_prefix.clone(),
        base_root_digest: transaction.base_root_digest().to_owned(),
        transaction_id: transaction.id()?,
        run_hash: run.hash().to_owned(),
        run_size: run.bytes().len() as u64,
        ref_updates: session.ref_updates.clone(),
        staged_objects,
    };
    let plan_bytes = serde_json::to_vec_pretty(&plan).map_err(|error| {
        CrabError::Internal(format!("protected capsule plan serialize: {error}"))
    })?;
    let plan_digest = blake3::hash(&plan_bytes).to_hex().to_string();
    let plan_size = plan_bytes.len() as u64;
    let upload_prefix = session.upload_prefix.trim_matches('/');
    let plan_path = object_store::path::Path::from(format!("{upload_prefix}/push-plan.json"));
    store
        .put_exact(&plan_path, bytes::Bytes::from(plan_bytes))
        .await?;
    store.flush_staging_object(&plan_path, plan_size).await?;
    crate::core::error::check_cancelled(cancel)?;

    let response = session
        .auth
        .finalize_push(
            &session.bucket,
            &session.prefix,
            session.ref_updates.clone(),
            &session.push_id,
            session.active_active_replication.clone(),
            session.active_active_writer.clone(),
        )
        .await?;
    if response.ref_updates != session.ref_updates {
        return Err(CrabError::AuthFailed {
            path: "protected capsule finalize returned mismatched ref updates".to_owned(),
        });
    }
    let outcome =
        protected_capsule_commit_metadata(&response, session.active_active_writer.as_deref())?;
    tracing::info!(
        push_id = %session.push_id,
        plan_digest,
        status = %response.status,
        "protected capsule push finalized"
    );
    Ok(outcome)
}

fn protected_capsule_commit_metadata(
    response: &crab_auth::PushFinalizeResponse,
    writer: Option<&str>,
) -> Result<Option<PushCommitMetadata>> {
    let fields = [
        response.operation_id.is_some(),
        response.coordinator_epoch.is_some(),
        response.writer_region.is_some(),
        response.manifest_generation.is_some(),
        response.commit_state.is_some(),
    ];
    if !fields.iter().any(|field| *field) {
        return Ok(None);
    }
    if !fields.iter().all(|field| *field) {
        return Err(CrabError::AuthFailed {
            path: "protected capsule finalize returned partial active-active metadata".to_owned(),
        });
    }
    Ok(Some(
        PushCommitMetadata {
            operation_id: response.operation_id.clone().ok_or_else(|| CrabError::AuthFailed {
                path: "protected capsule finalize omitted operation ID".to_owned(),
            })?,
            coordinator_epoch: response.coordinator_epoch.ok_or_else(|| CrabError::AuthFailed {
                path: "protected capsule finalize omitted coordinator epoch".to_owned(),
            })?,
            writer: writer
                .ok_or_else(|| CrabError::AuthFailed {
                    path: "protected capsule finalize returned coordinator metadata without a selected writer".to_owned(),
                })?
                .to_owned(),
            writer_region: response.writer_region.clone().ok_or_else(|| CrabError::AuthFailed {
                path: "protected capsule finalize omitted writer region".to_owned(),
            })?,
            // V1 finalize metadata is not a full consensus outcome. Never invent
            // a sequence from its manifest-generation diagnostic field.
            commit_sequence: None,
            commit_state: response.commit_state.ok_or_else(|| CrabError::AuthFailed {
                path: "protected capsule finalize omitted commit state".to_owned(),
            })?,
        },
    ))
}

pub(crate) async fn prepare_crab_auth_push(
    config: &Config,
    parsed_url: &CrabUrl,
    specs: &[PushSpec],
    cancel: &CancellationToken,
) -> Result<PreparedProtectedPush> {
    let ref_updates = protected_push_ref_updates(config, parsed_url, specs, cancel).await?;
    let auth = Arc::new(crab_auth::create_crab_auth_provider(
        crate::auth::crab_auth_client_config(&config.auth)?,
    )?);
    let (active_active_replication, active_active_writer) =
        protected_push_active_active_context(config, parsed_url)?;
    let prepared = auth
        .prepare_push(
            &parsed_url.bucket,
            &parsed_url.repo_path,
            ref_updates.clone(),
        )
        .await?;
    let store = crate::auth::build_protected_push_store(
        &parsed_url.bucket,
        prepared.credentials,
        &prepared.upload_prefix,
    )?;
    let session = ProtectedPushSession {
        ref_updates,
        push_id: prepared.push_id,
        upload_prefix: prepared.upload_prefix,
        active_active_writer,
        auth,
        bucket: parsed_url.bucket.clone(),
        prefix: parsed_url.repo_path.clone(),
        active_active_replication,
    };
    Ok(PreparedProtectedPush { store, session })
}

fn protected_push_active_active_context(
    config: &Config,
    parsed_url: &CrabUrl,
) -> Result<(Option<ActiveActiveReplicationConfig>, Option<String>)> {
    let Some(replication) = config
        .replication
        .as_ref()
        .filter(|replication| replication.is_active_active())
    else {
        return Ok((None, None));
    };

    crate::replication::validate_active_active_config(replication)?;
    let remote_url = format!("crab://{}/{}", parsed_url.bucket, parsed_url.repo_path);
    let writer =
        crate::replication::active_active_writer_name_for_remote(replication, Some(&remote_url))?;
    Ok((
        Some(crate::replication::active_active_coordination_config(
            replication,
        )),
        Some(writer),
    ))
}

async fn protected_push_ref_updates(
    config: &Config,
    parsed_url: &CrabUrl,
    specs: &[PushSpec],
    cancel: &CancellationToken,
) -> Result<Vec<PushRefUpdate>> {
    let read_store =
        crate::auth::build_repository_url_store(config, parsed_url, "fetch", cancel).await?;
    protected_push_ref_updates_from_store(&read_store, &parsed_url.repo_path, specs, cancel).await
}

async fn protected_push_ref_updates_from_store(
    read_store: &Store,
    repository_prefix: &str,
    specs: &[PushSpec],
    cancel: &CancellationToken,
) -> Result<Vec<PushRefUpdate>> {
    crate::core::error::check_cancelled(cancel)?;
    let requested_refs = specs
        .iter()
        .map(|spec| spec.dst.clone())
        .collect::<BTreeSet<_>>();
    let remote_refs = protected_remote_refs(read_store, repository_prefix, &requested_refs).await?;

    let mut seen = BTreeSet::new();
    let mut updates = Vec::with_capacity(specs.len());
    for spec in specs {
        if spec.src.is_empty() {
            return Err(CrabError::AuthFailed {
                path: "crab-auth protected push denies ref deletion until delete-ref policy exists"
                    .into(),
            });
        }
        if !seen.insert(spec.dst.as_str()) {
            return Err(CrabError::AuthFailed {
                path: format!(
                    "crab-auth protected push has duplicate destination {}",
                    spec.dst
                ),
            });
        }
        let new_oid = resolve_rev(&spec.src).ok_or_else(|| CrabError::Configuration {
            key: format!("could not resolve push source ref {}", spec.src),
            origin: "git rev-parse".into(),
        })?;
        updates.push(PushRefUpdate {
            ref_name: spec.dst.clone(),
            old_oid: remote_refs.get(&spec.dst).cloned(),
            new_oid,
        });
    }
    Ok(updates)
}

async fn protected_remote_refs(
    read_store: &Store,
    repository_prefix: &str,
    ref_names: &BTreeSet<String>,
) -> Result<BTreeMap<String, String>> {
    let router = StoreLayout::new(read_store.clone(), repository_prefix.to_owned());
    let layout = crab_storage::StoreLayout::new(
        read_store.as_storage().clone(),
        repository_prefix.to_owned(),
    );
    match crab_metadata::capsule_protocol::load_root(&layout).await {
        Ok(root) => {
            return crab_read::capsule_protocol::read_visible_refs_from_root_for_refs(
                &layout, &root, ref_names,
            )
            .await
            .map_err(CrabError::from);
        }
        Err(crab_metadata::error::MetadataError::Storage {
            source: crab_storage::StorageError::NotFound { .. },
        }) => {}
        Err(error) => return Err(error.into()),
    }
    match crate::metadata::manifest::read_repository_snapshot(read_store, &router).await {
        Ok(snapshot) => Ok(snapshot
            .journal
            .refs
            .into_iter()
            .filter(|(ref_name, _)| ref_names.contains(ref_name))
            .collect()),
        Err(CrabError::NotFound { path }) if path == router.manifest_path().as_ref() => {
            Ok(BTreeMap::default())
        }
        Err(error) => Err(error),
    }
}

fn resolve_rev(refspec: &str) -> Option<String> {
    let output = Command::new("git")
        .args(["rev-parse", refspec])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;

    if !output.status.success() {
        return None;
    }

    let sha = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if sha.is_empty() { None } else { Some(sha) }
}

#[cfg(test)]
#[path = "protected_push_tests.rs"]
mod tests;
