//! Guarded lifecycle apply, verified read-back, backup writer, and rollback.
//!
//! [`apply`] writes a pre-apply backup, then submits the rendered
//! lifecycle document through the provider's CAS-guarded `put`. On CAS
//! mismatch it re-reads the existing config, re-detects conflicts, and
//! retries up to 3 times before failing with
//! `TierLifecycleConflict [CRAB-E0300]`.
//!
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

use crab_types::time::now_rfc3339_millis;

use crate::core::error::{CrabError, Result};

use super::audit_shim::{self, AuditOp};
use super::conflict;
use super::provider::{Format, Guard, LifecycleProvider, Provider, RenderedLifecycle, TierPlan};

/// Maximum number of CAS retry attempts before giving up.
const MAX_CAS_RETRIES: u32 = 3;
const PROVIDER_VERIFY_ATTEMPTS: u32 = 3;
const MAX_LIFECYCLE_DOCUMENT_BYTES: usize = 8 * 1024 * 1024;
static BACKUP_FILE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// Options controlling the apply behavior.
#[derive(Debug, Clone)]
pub struct ApplyOpts {
    /// When `true`, preserve non-`crab-` rules and replace only
    /// crab-managed rules.
    pub merge: bool,
    /// When `true`, skip the actual `put` call and return early after
    /// conflict detection.
    pub dry_run: bool,
}

/// Outcome of a successful apply.
#[derive(Debug, Clone, Serialize)]
pub struct ApplyOutcome {
    /// CAS guard returned by the provider for subsequent writes.
    pub new_guard: GuardSummary,
    /// RFC 3339 timestamp when the provider accepted the write.
    pub applied_at: String,
    /// Path to the pre-apply backup file, if one was written.
    pub backup_path: Option<String>,
}

/// Serializable summary of a [`Guard`] for audit and structured output.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", content = "value")]
pub enum GuardSummary {
    Etag(String),
    Generation(u64),
    None,
}

impl From<&Guard> for GuardSummary {
    fn from(g: &Guard) -> Self {
        match g {
            Guard::Etag(e) => Self::Etag(e.clone()),
            Guard::Generation(n) => Self::Generation(*n),
            Guard::None => Self::None,
        }
    }
}

/// Payload written to the pre-apply backup JSON file.
///
/// `Deserialize` is needed by [`rollback`] to read the backup back.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct BackupPayload {
    pub(crate) provider: String,
    pub(crate) rendered_existing: Option<String>,
    #[serde(default)]
    pub(crate) rendered_applied: Option<String>,
    #[serde(default)]
    pub(crate) applied_rule_ids: Vec<String>,
    pub(crate) cas_guard: String,
    pub(crate) saved_at: String,
}

/// Apply a tier plan to the bucket via the given provider.
///
/// Flow:
/// 1. Fetch existing lifecycle and CAS guard.
/// 2. Detect conflicts; respect `opts.merge`.
/// 3. Reject providers that cannot supply a conditional-write guard.
/// 4. Write backup to `.crab/tier/backups/<ts>-pre-apply.json`.
/// 5. Call `prov.put(new_doc, guard)` with the CAS guard.
/// 6. On success: emit audit record, return `ApplyOutcome`.
/// 7. On CAS mismatch: re-read, re-detect, retry up to 3 times.
pub async fn apply(
    prov: &dyn LifecycleProvider,
    plan: &TierPlan,
    opts: ApplyOpts,
) -> Result<ApplyOutcome> {
    let new_rendered = prov.render(plan)?;

    let mut attempt = 0u32;
    loop {
        attempt += 1;
        debug!(
            attempt,
            max = MAX_CAS_RETRIES,
            "apply: starting CAS attempt"
        );

        // Step 1: fetch existing lifecycle and CAS guard.
        let existing = prov.get().await?;
        let guard = prov.cas_guard().await?;

        // Step 2: detect conflicts.
        let doc_to_apply = resolve_conflicts(existing.as_ref(), &new_rendered, &opts)?;

        // Dry-run must remain read-only, including the local worktree.
        if opts.dry_run {
            info!("dry-run: skipping put call");
            return Ok(ApplyOutcome {
                new_guard: guard
                    .as_ref()
                    .map_or(GuardSummary::None, GuardSummary::from),
                applied_at: now_rfc3339_millis()?,
                backup_path: None,
            });
        }

        require_conditional_guard(prov.kind(), guard.as_ref())?;

        // Persist recovery data before the provider mutation.
        let backup_path = write_backup(
            existing.as_ref(),
            &doc_to_apply,
            guard.as_ref(),
            &format!("{:?}", prov.kind()),
        )?;

        // Step 4: attempt the CAS-guarded put.
        match prov.put(&doc_to_apply, guard.clone()).await {
            Ok(outcome) => {
                verify_present(prov, &doc_to_apply, &backup_path).await?;
                let apply_outcome = ApplyOutcome {
                    new_guard: GuardSummary::from(&outcome.new_guard),
                    applied_at: outcome.applied_at,
                    backup_path: Some(backup_path),
                };
                audit_shim::record(AuditOp::TierApply, &apply_outcome);
                info!("lifecycle applied successfully");
                return Ok(apply_outcome);
            }
            Err(e) if is_cas_mismatch(&e) => {
                if let Err(error) = std::fs::remove_file(&backup_path) {
                    warn!(error = %error, path = %backup_path, "failed to remove unused CAS backup");
                }
                // Step 6: CAS mismatch — retry.
                if attempt >= MAX_CAS_RETRIES {
                    warn!(
                        attempts = attempt,
                        "CAS retry budget exhausted, failing with TierLifecycleConflict"
                    );
                    return Err(CrabError::TierLifecycleConflict {
                        prefix: ".crab/xorbs/".to_string(),
                        existing_id: "concurrent-modification".to_string(),
                        new_id: plan.rules.first().map(|r| r.id.clone()).unwrap_or_default(),
                    });
                }
                warn!(
                    attempt,
                    max = MAX_CAS_RETRIES,
                    "CAS mismatch, re-reading and retrying"
                );
            }
            Err(e) => return Err(e),
        }
    }
}

/// Detect conflicts and optionally merge, returning the document to apply.
fn resolve_conflicts(
    existing: Option<&RenderedLifecycle>,
    new: &RenderedLifecycle,
    opts: &ApplyOpts,
) -> Result<RenderedLifecycle> {
    let Some(existing) = existing else {
        return Ok(new.clone());
    };

    let has_user_rules = existing
        .rule_ids
        .iter()
        .any(|id| !conflict::is_crab_managed(id));
    let conflicts = conflict::detect_conflicts(Some(existing), new);

    if conflicts.is_empty() && !has_user_rules {
        return Ok(new.clone());
    }

    if opts.merge {
        debug!(
            conflicts = conflicts.len(),
            user_rules = has_user_rules,
            "existing lifecycle requires merge"
        );
        return conflict::merge(existing, new);
    }

    // Conflicts without merge — fail.
    if conflicts.is_empty() && has_user_rules {
        let existing_id = existing
            .rule_ids
            .iter()
            .find(|id| !conflict::is_crab_managed(id))
            .cloned()
            .unwrap_or_else(|| "user-managed-lifecycle-rule".to_string());
        return Err(CrabError::TierLifecycleConflict {
            prefix: ".crab/xorbs/".to_string(),
            existing_id,
            new_id: new.rule_ids.first().cloned().unwrap_or_default(),
        });
    }

    let first = &conflicts[0];
    Err(CrabError::TierLifecycleConflict {
        prefix: ".crab/xorbs/".to_string(),
        existing_id: first.existing_id.clone(),
        new_id: first.new_id.clone(),
    })
}

/// Check whether an error represents a CAS mismatch.
///
/// CAS mismatches surface as `CasConflict` from the provider put
/// implementation, or as `TierLifecycleConflict` when the re-read
/// detects a concurrent modification.
fn is_cas_mismatch(err: &CrabError) -> bool {
    matches!(err, CrabError::CasConflict { .. })
}

/// Write a pre-apply backup to `.crab/tier/backups/<ts>-<pid>-<seq>-pre-apply.json`.
///
/// Uses synchronous file IO because backup files are small.
/// Returns the backup file path on success.
fn write_backup(
    existing: Option<&RenderedLifecycle>,
    applied: &RenderedLifecycle,
    guard: Option<&Guard>,
    provider: &str,
) -> Result<String> {
    let ts = now_rfc3339_millis()?;
    // Replace colons in the timestamp for filesystem compatibility.
    let safe_ts = ts.replace(':', "-");

    let cwd = std::env::current_dir().map_err(CrabError::Io)?;
    let worktree = crate::git::worktree::WorktreeContext::resolve_from_path(&cwd)?;
    let backup_dir = worktree.shared_crab_dir.join("tier/backups");
    std::fs::create_dir_all(&backup_dir)?;

    let rendered_existing = existing
        .map(|rendered| {
            String::from_utf8(rendered.body.clone()).map_err(|error| {
                CrabError::Internal(format!(
                    "existing lifecycle is not UTF-8 and cannot be backed up: {error}"
                ))
            })
        })
        .transpose()?;
    let rendered_applied = String::from_utf8(applied.body.clone()).map_err(|error| {
        CrabError::Internal(format!(
            "rendered lifecycle is not UTF-8 and cannot be backed up: {error}"
        ))
    })?;
    if rendered_applied.len() > MAX_LIFECYCLE_DOCUMENT_BYTES
        || rendered_existing
            .as_ref()
            .is_some_and(|body| body.len() > MAX_LIFECYCLE_DOCUMENT_BYTES)
    {
        return Err(CrabError::Configuration {
            key: "tier lifecycle document size".to_owned(),
            origin: format!(
                "lifecycle documents must be at most {MAX_LIFECYCLE_DOCUMENT_BYTES} bytes"
            ),
        });
    }

    let guard_str = match guard {
        Some(Guard::Etag(e)) => format!("etag:{e}"),
        Some(Guard::Generation(g)) => format!("generation:{g}"),
        Some(Guard::None) | None => "none".to_string(),
    };

    let payload = BackupPayload {
        provider: provider.to_string(),
        rendered_existing,
        rendered_applied: Some(rendered_applied),
        applied_rule_ids: applied.rule_ids.clone(),
        cas_guard: guard_str,
        saved_at: ts,
    };

    let json = serde_json::to_string_pretty(&payload)
        .map_err(|e| CrabError::Internal(format!("failed to serialize backup payload: {e}")))?;

    let pid = std::process::id();
    for _ in 0..16 {
        let seq = BACKUP_FILE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let filename = format!("{safe_ts}-{pid}-{seq}-pre-apply.json");
        let backup_path = backup_dir.join(&filename);

        let mut file = match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&backup_path)
        {
            Ok(file) => file,
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err.into()),
        };
        file.write_all(json.as_bytes())?;
        file.sync_all()?;

        let path_str = std::env::current_dir()
            .ok()
            .and_then(|cwd| backup_path.strip_prefix(cwd).ok().map(PathBuf::from))
            .unwrap_or(backup_path)
            .to_string_lossy()
            .to_string();
        debug!(path = %path_str, "wrote pre-apply backup");
        return Ok(path_str);
    }

    Err(CrabError::Internal(
        "failed to allocate unique tier backup path".to_owned(),
    ))
}

/// Restore a prior lifecycle configuration from a backup file.
///
/// Reads the backup JSON at `backup_path`, extracts the
/// `rendered_existing` content, and restores it via `prov.put()`.
/// When the backup indicates no prior lifecycle existed, the policy created by
/// apply is deleted after the current provider state passes drift validation.
///
/// Emits an audit record on successful rollback.
pub async fn rollback(prov: &dyn LifecycleProvider, backup_path: &str) -> Result<()> {
    let metadata = std::fs::metadata(backup_path).map_err(|error| {
        CrabError::Internal(format!(
            "failed to read backup file '{backup_path}': {error}"
        ))
    })?;
    if metadata.len() > MAX_LIFECYCLE_DOCUMENT_BYTES as u64 * 2 {
        return Err(CrabError::Configuration {
            key: "tier backup size".to_owned(),
            origin: format!(
                "tier backup files must be at most {} bytes",
                MAX_LIFECYCLE_DOCUMENT_BYTES as u64 * 2
            ),
        });
    }
    let raw = std::fs::read_to_string(backup_path).map_err(|error| {
        CrabError::Internal(format!(
            "failed to read backup file '{backup_path}': {error}"
        ))
    })?;

    let payload: BackupPayload = serde_json::from_str(&raw).map_err(|error| {
        CrabError::Internal(format!(
            "failed to parse backup file '{backup_path}': {error}"
        ))
    })?;

    let provider = format!("{:?}", prov.kind());
    if payload.provider != provider {
        return Err(CrabError::Configuration {
            key: format!(
                "tier backup targets provider {}, current repository uses {provider}",
                payload.provider
            ),
            origin: backup_path.to_owned(),
        });
    }

    if let Some(applied) = payload.rendered_applied.as_ref() {
        let current = prov
            .get()
            .await?
            .ok_or_else(|| CrabError::TierLifecycleConflict {
                prefix: ".crab/xorbs/".to_owned(),
                existing_id: "missing-current-lifecycle".to_owned(),
                new_id: payload
                    .applied_rule_ids
                    .first()
                    .cloned()
                    .unwrap_or_default(),
            })?;
        let intended = RenderedLifecycle {
            format: lifecycle_format(prov.kind()),
            body: applied.as_bytes().to_vec(),
            rule_ids: payload.applied_rule_ids.clone(),
        };
        if !prov.equivalent(&current, &intended)? {
            return Err(CrabError::TierLifecycleConflict {
                prefix: ".crab/xorbs/".to_owned(),
                existing_id: current
                    .rule_ids
                    .first()
                    .cloned()
                    .unwrap_or_else(|| "provider-lifecycle-drift".to_owned()),
                new_id: intended.rule_ids.first().cloned().unwrap_or_default(),
            });
        }
    }

    let guard = prov.cas_guard().await?;
    require_conditional_guard(prov.kind(), guard.as_ref())?;
    if let Some(body) = payload.rendered_existing {
        let restored = RenderedLifecycle {
            format: lifecycle_format(prov.kind()),
            body: body.into_bytes(),
            rule_ids: Vec::new(),
        };
        prov.put(&restored, guard).await?;
        verify_present(prov, &restored, backup_path).await?;
        info!(backup = %backup_path, "lifecycle rolled back to pre-apply state");
    } else {
        prov.delete(guard).await?;
        verify_absent(prov, backup_path).await?;
        info!(backup = %backup_path, "lifecycle created by apply was deleted");
    }

    audit_shim::record(
        AuditOp::TierRollback,
        &serde_json::json!({
            "backup_path": backup_path,
            "provider": payload.provider,
            "saved_at": payload.saved_at,
        }),
    );

    Ok(())
}

async fn verify_present(
    prov: &dyn LifecycleProvider,
    intended: &RenderedLifecycle,
    backup_path: &str,
) -> Result<()> {
    for attempt in 1..=PROVIDER_VERIFY_ATTEMPTS {
        if let Some(current) = prov.get().await?
            && prov.equivalent(&current, intended)?
        {
            return Ok(());
        }
        if attempt < PROVIDER_VERIFY_ATTEMPTS {
            tokio::time::sleep(std::time::Duration::from_millis(u64::from(attempt) * 100)).await;
        }
    }
    Err(CrabError::Internal(format!(
        "lifecycle provider read-back differs from requested policy; inspect or restore from {backup_path}"
    )))
}

async fn verify_absent(prov: &dyn LifecycleProvider, backup_path: &str) -> Result<()> {
    for attempt in 1..=PROVIDER_VERIFY_ATTEMPTS {
        if prov.get().await?.is_none() {
            return Ok(());
        }
        if attempt < PROVIDER_VERIFY_ATTEMPTS {
            tokio::time::sleep(std::time::Duration::from_millis(u64::from(attempt) * 100)).await;
        }
    }
    Err(CrabError::Internal(format!(
        "lifecycle provider still returns a policy after rollback delete; inspect {backup_path}"
    )))
}

/// Refuse lifecycle mutations when the provider explicitly reports that it
/// cannot guard the replacement. A read/verify sequence cannot prevent an
/// external writer from winning between the read and the unconditional PUT.
fn require_conditional_guard(provider: Provider, guard: Option<&Guard>) -> Result<()> {
    if matches!(guard, Some(Guard::None)) {
        return Err(CrabError::TierProviderUnsupported {
            provider: format!(
                "{provider:?} lifecycle mutation requires a provider conditional-write guard"
            ),
        });
    }
    Ok(())
}

fn lifecycle_format(provider: Provider) -> Format {
    match provider {
        Provider::S3 => Format::Xml,
        Provider::Gcs | Provider::Azure => Format::Json,
    }
}

#[cfg(test)]
#[path = "apply_tests.rs"]
mod tests;
