//! Coalesce local push bursts into a single best-effort standalone repack.

use std::fs::File;
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::Duration;

use tokio_util::sync::CancellationToken;

use crate::core::error::{CrabError, Result};
use crate::git::worktree::WorktreeContext;

tokio::task_local! {
    // Only the binary's writer entry points can launch another CLI. SDK and
    // service calls share the publisher but never inherit process ownership.
    static REQUEST: OnceLock<blake3::Hash>;
}

pub(super) fn binding(
    store: &crab_storage::Store,
    prefix: &str,
    digest: &str,
) -> Option<blake3::Hash> {
    let mut hash = blake3::Hasher::new();
    hash.update(store.target_identity()?);
    hash.update(digest.as_bytes());
    hash.update(prefix.as_bytes());
    Some(hash.finalize())
}

pub(crate) fn committed(
    layout: &crab_storage::StoreLayout<crab_storage::Store>,
    digest: &str,
    backlog: u64,
) {
    // The receipt is a trigger only. The worker recaptures the authenticated
    // repository and applies the normal reader and byte budgets.
    if backlog != 0
        && backlog.is_multiple_of(128)
        && let Some(target) = binding(layout.store(), layout.repo_prefix(), digest)
    {
        let _ = REQUEST.try_with(|slot| slot.set(target));
    }
}

/// Run a CLI writer and hand off at most one pass after its pins and audit are settled.
pub async fn schedule<T>(writer: impl Future<Output = Result<T>>) -> Result<T> {
    REQUEST
        .scope(OnceLock::new(), async {
            let outcome = writer.await?;
            if let Some(target) = REQUEST.with(|slot| slot.get().copied())
                && let Err(error) = launch(target)
            {
                tracing::warn!(%error, "push committed, automatic repack could not start");
            }
            Ok(outcome)
        })
        .await
}

fn launch(target: blake3::Hash) -> Result<()> {
    let context = WorktreeContext::resolve()?;
    // A running worker already observes this push via the audit append.
    // This probe only avoids a spawn. The child still arbitrates launch races.
    if let Ok(file) = File::options()
        .write(true)
        .open(context.common_git_dir.join("crab-repack.lock"))
        && matches!(file.try_lock(), Err(std::fs::TryLockError::WouldBlock))
    {
        return Ok(());
    }
    let local = gix_config::File::from_path_no_includes(
        context.common_git_dir.join("config"),
        gix_config::Source::Local,
    );
    if !local.is_ok_and(|git| matches!(git.boolean("crab.autoMaintenance"), None | Some(Ok(true))))
    {
        return Ok(());
    }
    let mut worker = Command::new(std::env::current_exe()?);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        worker.arg0("crab").process_group(0);
    }
    // A writer exits immediately. Inheriting Git's protocol pipes would keep
    // its caller waiting for the entire checkpoint.
    worker
        .args([
            "maintenance",
            "run",
            "--expected-readers",
            "2",
            "--after-push",
        ])
        .arg(target.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(())
}

pub(super) async fn quiet_checkout(cancel: &CancellationToken) -> Result<Option<File>> {
    let context = WorktreeContext::resolve()?;
    let path = context.common_git_dir.join("crab-repack.lock");
    let guard = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?;
    if let Err(error) = guard.try_lock() {
        return match error {
            std::fs::TryLockError::WouldBlock => Ok(None),
            std::fs::TryLockError::Error(error) => Err(error.into()),
        };
    }
    // The existing audit append is only an activity signal. No foreground
    // timestamp writes, object-store polling or deletion authority are needed.
    let audit = context
        .main_worktree_root
        .join(crate::audit::default_log_path());
    // Leave the first fetch and pull room to finish before the worker starts
    // reading the same history. Reset the quiet window on every local burst.
    let mut quiet_seconds = 0;
    let mut size = std::fs::metadata(&audit)?.len();
    for _ in 0..120 {
        tokio::select! {
            () = cancel.cancelled() => return Err(CrabError::Cancelled),
            () = tokio::time::sleep(Duration::from_secs(1)) => {}
        }
        let next = std::fs::metadata(&audit)?.len();
        quiet_seconds = if size == next { quiet_seconds + 1 } else { 0 };
        if quiet_seconds == 12 {
            return Ok(Some(guard));
        }
        size = next;
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[tokio::test]
    async fn only_interval_boundaries_request_one_pass_per_cli_session() {
        let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()))
            .with_target_identity([1; 32]);
        let layout = crab_storage::StoreLayout::new(store, "org/repo".to_owned());
        let digest = "a".repeat(64);
        committed(&layout, &digest, 128);
        REQUEST
            .scope(OnceLock::new(), async {
                for backlog in [0, 1, 127, 129] {
                    committed(&layout, &digest, backlog);
                    assert!(REQUEST.with(|slot| slot.get().is_none()));
                }
                committed(&layout, &digest, 128);
                committed(&layout, &"b".repeat(64), 256);
                assert_eq!(
                    REQUEST.with(|slot| slot.get().copied()),
                    binding(layout.store(), layout.repo_prefix(), &digest)
                );
            })
            .await;
    }

    #[test]
    fn another_endpoint_prefix_or_root_cannot_reuse_a_handoff() {
        let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
        let digest = "a".repeat(64);
        assert!(binding(&store, "org/repo", &digest).is_none());
        let store = store.with_target_identity([1; 32]);
        let expected = binding(&store, "org/repo", &digest).unwrap();
        let other = store.clone().with_target_identity([2; 32]);
        for wrong in [
            binding(&other, "org/repo", &digest),
            binding(&store, "org/other", &digest),
            binding(&store, "org/repo", &"b".repeat(64)),
        ] {
            assert_ne!(wrong, Some(expected));
        }
    }
}
