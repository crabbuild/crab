use crab_xet::hash::MerkleHash;
use std::collections::HashSet;
use std::path::Path;
use std::process::Command;
use tokio_util::sync::CancellationToken;

use crate::core::error::{CrabError, Result};
use crab_staging::{PublicationIntentId, StagingArea, StagingAreaReadOnly};

/// Stage repository metadata paths and propagate Git failures.
pub(crate) fn stage_paths(repo_root: &Path, paths: &[&str]) -> Result<()> {
    if paths.is_empty() {
        return Ok(());
    }

    let output = Command::new("git")
        .arg("add")
        .arg("--")
        .args(paths)
        .current_dir(repo_root)
        .output()?;
    if output.status.success() {
        return Ok(());
    }

    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let detail = if !stderr.trim().is_empty() {
        stderr.trim()
    } else if !stdout.trim().is_empty() {
        stdout.trim()
    } else {
        "no diagnostic output"
    };
    Err(CrabError::Internal(format!(
        "git add repository metadata failed: {detail}"
    )))
}

/// Fingerprint the complete semantic state of one Git index path.
pub(crate) fn git_index_path_state(index: &gix_index::File, path: &bstr::BStr) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"crab git index path state v1\0");
    if let Some(range) = index.entry_range(path) {
        for entry in &index.entries()[range] {
            hasher.update(&entry.flags.bits().to_le_bytes());
            hasher.update(&entry.mode.bits().to_le_bytes());
            hasher.update(entry.id.as_bytes());
        }
    }
    hasher.finalize().to_hex().to_string()
}

/// Reconcile shared staging publications while holding the Git index lock.
pub(crate) async fn reconcile_publication_intents(
    staging: &StagingAreaReadOnly,
    repo_root: &Path,
    cancel: &CancellationToken,
) -> Result<()> {
    crate::core::error::check_cancelled(cancel)?;
    if staging.unresolved_publication_intents()?.is_empty() {
        return Ok(());
    }
    let (_index_lock, index) = lock_publication_index(repo_root)?;
    // Another shared recovery may have completed before lock acquisition.
    // Read intents again under the lock rather than acting on a stale list.
    let actions = publication_recovery_actions(
        staging.unresolved_publication_intents()?,
        &index,
        repo_root,
        cancel,
    )?;
    for action in actions {
        crate::core::error::check_cancelled(cancel)?;
        match action {
            PublicationRecoveryAction::Publish(intent_id) => {
                staging.publish_publication_intent(&intent_id)?;
            }
            PublicationRecoveryAction::Rollback(intent_id, history) => {
                if !history.is_empty() {
                    staging.preserve_publication_history(&intent_id, &history, cancel)?;
                }
                staging.rollback_publication_intent(&intent_id).await?;
            }
        }
    }
    Ok(())
}

/// Reconcile exclusive staging publications while holding the Git index lock.
pub(crate) fn reconcile_publication_intents_writer(
    staging: &StagingArea,
    repo_root: &Path,
    cancel: &CancellationToken,
) -> Result<()> {
    crate::core::error::check_cancelled(cancel)?;
    if staging.unresolved_publication_intents()?.is_empty() {
        return Ok(());
    }
    let (_index_lock, index) = lock_publication_index(repo_root)?;
    // Another shared recovery may have completed before lock acquisition.
    // Read intents again under the lock rather than acting on a stale list.
    let actions = publication_recovery_actions(
        staging.unresolved_publication_intents()?,
        &index,
        repo_root,
        cancel,
    )?;
    for action in actions {
        crate::core::error::check_cancelled(cancel)?;
        match action {
            PublicationRecoveryAction::Publish(intent_id) => {
                staging.publish_publication_intent(&intent_id)?;
            }
            PublicationRecoveryAction::Rollback(intent_id, history) => {
                if !history.is_empty() {
                    staging.preserve_publication_history(&intent_id, &history, cancel)?;
                }
                staging.rollback_publication_intent(&intent_id)?;
            }
        }
    }
    Ok(())
}

/// Reconcile complete external batches against a stable Git index during maintenance.
pub(crate) fn reconcile_delegated_publications(
    staging: &StagingArea,
    repo_root: &Path,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<usize> {
    crate::core::error::check_cancelled(cancel)?;
    if staging.delegated_publications()?.is_empty() {
        return Ok(0);
    }
    let (_index_lock, index) = lock_publication_index(repo_root)?;
    let repo = gix::open(repo_root).map_err(|error| CrabError::Io(std::io::Error::other(error)))?;
    let mut accepted = std::collections::HashMap::new();
    // Delegation freezes membership. Re-read under Git's lock and retain it
    // through all promotions; a filter response alone cannot attest acceptance.
    for lease in staging.delegated_publications()? {
        crate::core::error::check_cancelled(cancel)?;
        let matches = delegated_pointer_matches(&repo, &index, &lease)?;
        accepted
            .entry(lease.batch_id)
            .and_modify(|all: &mut bool| *all &= matches)
            .or_insert(matches);
    }
    let mut published = 0;
    for (batch_id, matches) in accepted {
        crate::core::error::check_cancelled(cancel)?;
        if matches {
            staging.mark_batch_published(&batch_id)?;
            published += 1;
        }
    }
    // Missing/different entries may be --defer work or older unpushed history.
    // Releasing them needs additional evidence; current index absence is insufficient.
    Ok(published)
}

fn delegated_pointer_matches(
    repo: &gix::Repository,
    index: &gix_index::File,
    lease: &crab_staging::DelegatedPublication,
) -> Result<bool> {
    use bstr::ByteSlice;
    use crab_types::pointer::{MAX_POINTER_SIZE, Pointer, is_supported_version_line};
    use gix_index::entry::{Mode, Stage};

    let Some(entry) =
        index.entry_by_path_and_stage(lease.path_bytes.as_bstr(), Stage::Unconflicted)
    else {
        return Ok(false);
    };
    if !matches!(entry.mode, Mode::FILE | Mode::FILE_EXECUTABLE) {
        return Ok(false);
    }
    // A user can replace a staged pointer with a raw blob. Check its header
    // before materializing it so maintenance cannot allocate a 10-GiB file.
    let header = repo
        .find_header(entry.id)
        .map_err(|error| CrabError::Io(std::io::Error::other(error)))?;
    if header.kind() != gix_object::Kind::Blob {
        return Err(CrabError::CorruptObject {
            path: entry.id.to_string(),
            reason: "Git index file does not reference a blob".to_owned(),
        });
    }
    if header.size() > MAX_POINTER_SIZE as u64 {
        return Ok(false);
    }
    let blob = repo
        .find_blob(entry.id)
        .map_err(|error| CrabError::Io(std::io::Error::other(error)))?;
    let actual = gix_object::compute_hash(repo.object_hash(), gix_object::Kind::Blob, &blob.data)
        .map_err(|error| CrabError::Io(std::io::Error::other(error)))?;
    if actual != entry.id {
        return Err(CrabError::CorruptObject {
            path: entry.id.to_string(),
            reason: "Git index blob hash mismatch".to_owned(),
        });
    }
    let first = blob
        .data
        .split(|byte| *byte == b'\n')
        .next()
        .unwrap_or_default();
    if !std::str::from_utf8(first).is_ok_and(is_supported_version_line) {
        return Ok(false);
    }
    let pointer =
        Pointer::parse(&blob.data).map_err(|error| CrabError::Io(std::io::Error::other(error)))?;
    Ok(pointer.file_hash == <[u8; 32]>::from(lease.file_hash) && pointer.size == lease.size)
}

enum PublicationRecoveryAction {
    Publish(PublicationIntentId),
    Rollback(PublicationIntentId, Vec<MerkleHash>),
}

fn lock_publication_index(repo_root: &Path) -> Result<(gix_lock::Marker, gix_index::File)> {
    use gix_index::{File, decode};

    let index_path =
        crate::git::worktree::WorktreeContext::resolve_from_path(repo_root)?.index_path();
    // Holding Git's lock through staging mutation prevents retirement while
    // another writer is still installing the pointer. Fail immediately to
    // avoid Git-index/staging lock inversion with an active filter child.
    let index_lock = gix_lock::Marker::acquire_to_hold_resource(
        &index_path,
        gix_lock::acquire::Fail::Immediately,
        None,
    )
    .map_err(|error| CrabError::Io(std::io::Error::other(error)))?;
    let index = File::at_or_default(
        &index_path,
        gix_hash::Kind::Sha1,
        false,
        decode::Options::default(),
    )
    .map_err(|error| {
        CrabError::Internal(format!(
            "failed to read Git index for add publication recovery: {error}"
        ))
    })?;

    Ok((index_lock, index))
}

fn publication_recovery_actions(
    intents: Vec<crab_staging::UnresolvedPublicationIntent>,
    index: &gix_index::File,
    repo_root: &Path,
    cancel: &CancellationToken,
) -> Result<Vec<PublicationRecoveryAction>> {
    use bstr::ByteSlice;
    use gix_index::entry;

    let mut actions = Vec::with_capacity(intents.len());
    let mut rollbacks = Vec::new();
    for intent in intents {
        let new_matches = intent
            .entries
            .iter()
            .filter(|expected| {
                index
                    .entry_by_path_and_stage(
                        expected.path_bytes.as_bstr(),
                        entry::Stage::Unconflicted,
                    )
                    .is_some_and(|actual| actual.id.to_string() == expected.expected_pointer_oid)
            })
            .count();
        let old_matches = intent
            .entries
            .iter()
            .filter(|expected| {
                git_index_path_state(index, expected.path_bytes.as_bstr())
                    == expected.previous_index_state
            })
            .count();
        if new_matches == intent.entries.len() {
            actions.push(PublicationRecoveryAction::Publish(intent.intent_id));
        } else if old_matches == intent.entries.len() {
            rollbacks.push(intent);
        } else {
            return Err(CrabError::StagingCorrupt(format!(
                "add publication {} has an ambiguous Git index state ({new_matches}/{} new paths, {old_matches}/{} prior paths); restore one complete index state, then retry",
                intent.intent_id.as_str(),
                intent.entries.len(),
                intent.entries.len(),
            )));
        }
    }
    let wanted = rollbacks
        .iter()
        .flat_map(|intent| intent.entries.iter())
        .map(|entry| entry.expected_pointer_oid.clone())
        .collect::<HashSet<_>>();
    let committed = committed_pointer_oids(repo_root, &wanted, cancel)?;
    for intent in rollbacks {
        let history = intent
            .entries
            .iter()
            .filter(|entry| committed.contains(&entry.expected_pointer_oid))
            .map(|entry| entry.recipe_hash)
            .collect();
        actions.push(PublicationRecoveryAction::Rollback(
            intent.intent_id,
            history,
        ));
    }
    Ok(actions)
}

fn committed_pointer_oids(
    repo_root: &Path,
    wanted: &HashSet<String>,
    cancel: &CancellationToken,
) -> Result<HashSet<String>> {
    use std::io::{BufRead, Read};
    if wanted.is_empty() {
        return Ok(HashSet::new());
    }
    // Only crash recovery needs this local history walk. Stream OIDs from refs
    // and reflogs: an old index alone cannot authorize deleting committed bytes.
    let mut command = Command::new("git");
    command
        .current_dir(repo_root)
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .args([
            "--no-replace-objects",
            "rev-list",
            "--all",
            "--reflog",
            "--objects",
            "--no-object-names",
            "--use-bitmap-index",
        ]);
    for name in super::process::GIT_ENV_REMOVALS {
        command.env_remove(name);
    }
    let output = super::process::run(
        command,
        cancel,
        None::<fn(std::process::ChildStdin) -> Result<()>>,
        |stdout| {
            let mut found = HashSet::new();
            let mut reader = std::io::BufReader::new(stdout);
            let mut line = String::with_capacity(41);
            loop {
                crate::core::error::check_cancelled(cancel)?;
                line.clear();
                let count = (&mut reader).take(42).read_line(&mut line)?;
                if count == 0 {
                    break;
                }
                let oid = line
                    .strip_suffix('\n')
                    .filter(|oid| oid.len() == 40 && oid.bytes().all(|b| b.is_ascii_hexdigit()))
                    .ok_or_else(|| {
                        CrabError::Internal(
                            "Git recovery history scan returned an invalid object ID".to_owned(),
                        )
                    })?;
                if wanted.contains(oid) {
                    found.insert(oid.to_owned());
                }
            }
            Ok(found)
        },
    )?;
    // Git can exit zero while skipping unavailable reflog tips. A diagnostic
    // means this walk cannot attest absence and authorize payload deletion.
    if !output.status.success() || !output.stderr.is_empty() {
        return Err(CrabError::Internal(format!(
            "Git recovery history scan did not complete cleanly ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(output.stdout)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test assertions")]
#[path = "index_tests.rs"]
mod tests;
