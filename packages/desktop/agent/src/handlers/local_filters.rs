use std::path::{Path, PathBuf};

use crate::repository::{ReadScope, git_output};
use crate::{AgentError, Result, shellout};

// Keep the checkout's Git LFS filters, including when rehydrating cached
// files offline. Crab's direct-storage filters use a different transport.
pub(super) async fn prepare_transfer(root: &Path, scope: &ReadScope, hydrate: bool) -> Result<()> {
    let origin = git_output(root, &["config", "--get", "remote.origin.url"], scope).await?;
    if origin.status.success() && origin.stdout.starts_with(b"https://") {
        let filter = git_output(root, &["config", "--get", "filter.lfs.process"], scope).await?;
        if filter.status.success() && filter.stdout.starts_with(b"git-lfs filter-process") {
            return Ok(());
        }
        if !filter.status.success() {
            let clean = git_output(root, &["config", "--get", "filter.lfs.clean"], scope).await?;
            if clean.status.success() && clean.stdout.starts_with(b"git-lfs clean") {
                return Ok(());
            }
        }
        if shellout::signed_in(String::from_utf8(origin.stdout)?.trim()).await? {
            if hydrate {
                return Err(AgentError::Other(
                    "The configured Git LFS filter is incompatible with Crab Server.".into(),
                ));
            }
            return Ok(());
        }
    }
    configure(root, scope.options()).await
}

pub(super) async fn configure(root: &Path, options: crab_sdk::operation::Options) -> Result<()> {
    let git_name = if cfg!(windows) { "git.exe" } else { "git" };
    let git = executable(root, Path::new(git_name))?;
    let selected_crab = shellout::resolve_crab_bin();
    let crab = executable(root, &selected_crab)?;
    let tools = crab_sdk::local::Tools::new(git, crab)?;
    let local = crab_sdk::local::Options::new(tools);
    let client = crab_sdk::Client::builder().local(local).build()?;
    // Explicit working-tree writes need the paired clean filters, including in
    // plain Git clones. Otherwise verified hydration becomes raw binary Git
    // content when its stat cache is invalidated.
    let operation = client
        .configure_local(root)
        .with_options(options)
        .await
        .map(drop)
        .map_err(AgentError::from);
    let cleanup = client.close().await.map_err(AgentError::from);
    match (operation, cleanup) {
        (Err(operation), Err(cleanup)) => Err(AgentError::Cleanup {
            operation: Box::new(operation),
            cleanup: Box::new(cleanup),
        }),
        (Err(error), _) | (_, Err(error)) => Err(error),
        (Ok(()), Ok(())) => Ok(()),
    }
}

fn executable(root: &Path, program: &Path) -> Result<PathBuf> {
    if program.is_absolute() || program.components().count() > 1 {
        return Ok(root.join(program));
    }
    let search = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&search)
        .map(|directory| root.join(directory).join(program))
        .find(|candidate| {
            let Ok(metadata) = candidate.metadata() else {
                return false;
            };
            if !metadata.is_file() {
                return false;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                metadata.permissions().mode() & 0o111 != 0
            }
            #[cfg(not(unix))]
            true
        })
        .ok_or_else(|| AgentError::Other(format!("{} is unavailable on PATH", program.display())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn offline_transfer_preserves_git_lfs_filters() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        for args in [
            &["init", "--quiet"][..],
            &[
                "config",
                "remote.origin.url",
                "https://git.example.invalid/org/repo.git",
            ],
            &[
                "config",
                "filter.lfs.process",
                "git-lfs filter-process --skip",
            ],
        ] {
            let status = std::process::Command::new("git")
                .args(args)
                .current_dir(root)
                .status()
                .unwrap();
            assert!(status.success());
        }
        let path = root.join(".git/config");
        let before = std::fs::read(&path).unwrap();
        prepare_transfer(root, &ReadScope::default(), true)
            .await
            .unwrap();
        assert_eq!(std::fs::read(path).unwrap(), before);
    }

    #[tokio::test]
    #[ignore = "requires CRAB_BIN pointing to the matching native runtime"]
    async fn materialization_configuration_cancellation_preserves_git_settings() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let output = std::process::Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(root)
            .output()
            .unwrap();
        assert!(output.status.success());
        let path = root.join(".git/config");
        let before = std::fs::read(&path).unwrap();
        let cancellation = crab_sdk::operation::Cancellation::default();
        cancellation.cancel();
        let result = configure(
            root,
            crab_sdk::operation::Options::default().with_cancellation(cancellation),
        )
        .await;
        assert!(result.is_err());
        assert_eq!(std::fs::read(path).unwrap(), before);
    }
}
