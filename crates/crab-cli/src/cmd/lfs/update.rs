//! `crab lfs update` — update git hooks and filter configuration for LFS.
//!
//! Re-applies repository-scoped pre-push hook and transfer-agent
//! configuration to match the current Crab binary version.

use std::path::Path;
use std::process::Command;

use crate::core::error::{CrabError, Result};

/// Run `crab lfs update` with the given flags.
///
/// Updates the pre-push hook and filter configuration to the current
/// crab version. With `--force`, overwrites modified hooks. With
/// `--manual`, prints the commands instead of executing them.
pub fn run_lfs_update(force: bool, manual: bool) -> Result<()> {
    let cwd = std::env::current_dir()?;
    run_lfs_update_in(&cwd, force, manual)
}

/// Testable inner implementation that accepts an explicit root directory.
pub fn run_lfs_update_in(root: &Path, force: bool, manual: bool) -> Result<()> {
    let bin = crate::cmd::init::crab_binary_path();

    if manual {
        print_manual_instructions(&bin);
        return Ok(());
    }

    // Update only this repository. A version update must not reintroduce the
    // historical global standalone-agent interception.
    update_config(root, &bin)?;

    // Update the pre-push hook.
    update_pre_push_hook(root, force)?;

    eprintln!("Updated git hooks and LFS configuration.");
    Ok(())
}

/// Print the commands the user should run manually.
fn print_manual_instructions(bin: &str) {
    println!("Run the following commands to update LFS configuration:");
    println!();
    println!("  git config --local lfs.customtransfer.crab.path \"{bin}\"");
    println!("  git config --local lfs.customtransfer.crab.args lfs-transfer-agent");
    println!("  git config --local lfs.customtransfer.crab.concurrent true");
    println!("  git config --local lfs.customtransfer.crab.direction both");
    println!("  git config --local lfs.standalonetransferagent crab");
    println!("  git config --local filter.lfs.clean \"{bin} lfs clean -- %f\"");
    println!("  git config --local filter.lfs.smudge \"{bin} lfs smudge -- %f\"");
    println!("  git config --local filter.lfs.process \"{bin} lfs filter-process\"");
    println!("  git config --local filter.lfs.required true");
    println!();
    println!("Replace pre-push in the directory printed by:");
    println!("  git rev-parse --git-path hooks");
    println!();
    for line in super::install::pre_push_hook_content().lines() {
        println!("  {line}");
    }
}

/// Update the transfer agent config entries to the current binary path.
fn update_config(root: &Path, bin: &str) -> Result<()> {
    let configs = [
        ("lfs.customtransfer.crab.path", bin.to_owned()),
        (
            "lfs.customtransfer.crab.args",
            "lfs-transfer-agent".to_owned(),
        ),
        ("lfs.customtransfer.crab.concurrent", "true".to_owned()),
        ("lfs.customtransfer.crab.direction", "both".to_owned()),
        ("lfs.standalonetransferagent", "crab".to_owned()),
        ("filter.lfs.clean", format!("{bin} lfs clean -- %f")),
        ("filter.lfs.smudge", format!("{bin} lfs smudge -- %f")),
        ("filter.lfs.process", format!("{bin} lfs filter-process")),
        ("filter.lfs.required", "true".to_owned()),
    ];

    for (key, value) in configs {
        let output = Command::new("git")
            .args(["config", "--local", key, &value])
            .current_dir(root)
            .output()
            .map_err(|e| CrabError::Configuration {
                key: key.to_owned(),
                origin: format!("failed to run git config: {e}"),
            })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(CrabError::Configuration {
                key: key.to_owned(),
                origin: format!("git config failed: {stderr}"),
            });
        }

        tracing::debug!(key, value, "updated git config");
    }

    Ok(())
}

/// Update the pre-push hook.
///
/// Uses the same fail-closed ownership and composition rules as install.
fn update_pre_push_hook(root: &Path, force: bool) -> Result<()> {
    let hooks_dir = super::hooks_dir_from(root)?;
    super::install::install_pre_push_hook_at(&hooks_dir, force)
}

#[cfg(test)]
#[path = "update_tests.rs"]
mod tests;
