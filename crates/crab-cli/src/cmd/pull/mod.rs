//! `crab pull` — git pull + conditional auto-hydration.
//!
//! Owns Git pull through completion or cancellation, then conditionally
//! hydrates changed pointer files using repository-root-relative policy.

use std::path::Path;
use std::time::Instant;

use tokio_util::sync::CancellationToken;

use crate::cmd::hosted::git as hosted;
use crate::core::config::Config;
use crate::core::error::{Result, check_cancelled};
use crate::core::output::{JsonlStream, OutputMode, emit_json};
use crate::core::pattern::{PatternFilter, build_filter};
use crate::core::style::CliStyle;
use crate::git::worktree::WorktreeContext;
use crate::read::PointerCandidate;

mod git;

/// Fetch selection pinned before the CLI loads project environment variables.
pub struct PullArgs {
    remote: String,
    url: String,
    branch: Option<String>,
    no_hydrate: bool,
    mode: OutputMode,
}

impl PullArgs {
    pub fn resolve(
        remote: Option<&str>,
        branch: Option<String>,
        no_hydrate: bool,
        mode: OutputMode,
    ) -> Result<Self> {
        let current = super::push::current_branch();
        // Fetch selection ignores pushRemote, pushDefault and pushurl.
        let upstream = match current.as_deref() {
            Some(name) => hosted::remote_config(&format!("branch.{name}.remote"))?,
            None => None,
        };
        let selected = remote.or(upstream.as_deref()).unwrap_or("origin");
        let remote = selected.to_owned();
        let url = if selected == "." {
            // Git uses "." for a tracking branch in the same repository.
            remote.clone()
        } else {
            hosted::remote_config(&format!("remote.{remote}.url"))?.ok_or(
                crate::core::error::ServerError::Input(
                    "Choose a configured Git fetch remote with --remote",
                ),
            )?
        };
        // Preserve Git's merge ref for a tracked branch. Other remotes
        // need an explicit ref, even for a same-name branch.
        let branch = match (branch, current) {
            (None, Some(name))
                if upstream.as_deref() != Some(selected)
                    || hosted::remote_config(&format!("branch.{name}.merge"))?.is_none() =>
            {
                Some(name)
            }
            (branch, _) => branch,
        };
        Ok(Self {
            remote,
            url,
            branch,
            no_hydrate,
            mode,
        })
    }

    pub fn is_https(&self) -> bool {
        self.url.starts_with("https://")
    }

    fn finish(&self, changed_files: usize, hydrated: u64) -> Result<()> {
        if !self.mode.is_machine() {
            return Ok(());
        }
        let result = serde_json::json!({
            "remote": self.remote,
            "changed_files": changed_files,
            "hydrated": hydrated,
        });
        match self.mode {
            OutputMode::Json => emit_json("pull", "1.0", &result)?,
            OutputMode::Jsonl => {
                JsonlStream::new("pull.event", "1.0", std::io::stdout()).emit_result(&result)?;
            }
            OutputMode::Text => {}
        }
        Ok(())
    }
}

/// Run the `crab pull` command: git pull + conditional hydration.
pub async fn run_pull(args: &PullArgs, cancel: &CancellationToken) -> Result<()> {
    let style = CliStyle::resolve(args.mode);
    let start = Instant::now();
    check_cancelled(cancel)?;
    let cwd = std::env::current_dir()?;
    let repo_root = WorktreeContext::resolve_from_path(&cwd)?.current_worktree_root;

    let transport = hosted::read_transport(
        &repo_root,
        &args.url,
        &args.remote,
        args.no_hydrate.then_some(true),
    )
    .await?;
    if args.is_https() || args.url.starts_with("crab://") {
        hosted::check_remote_url(&repo_root, &args.remote, &args.url, false)?;
    }
    // Phase 1: git pull
    if !args.mode.is_machine() {
        eprintln!(
            "Pulling from {}/{}\u{2026}",
            args.remote,
            args.branch.as_deref().unwrap_or("(current branch)")
        );
    }

    let changed_files = git::pull(
        &repo_root,
        &args.remote,
        args.branch.as_deref(),
        !args.mode.is_machine(),
        match transport {
            Some(cmd) => git::Transport::Hosted(cmd.into_std()),
            None if args.url.starts_with("crab://") => git::Transport::Storage,
            None => git::Transport::Git,
        },
        cancel,
    )
    .await?;

    let pull_elapsed = start.elapsed();

    if changed_files.is_empty() {
        if !args.mode.is_machine() {
            eprintln!(
                "{}",
                style.ok(&format!(
                    "Already up to date ({:.1}s)",
                    pull_elapsed.as_secs_f64()
                ))
            );
        }
        return args.finish(changed_files.len(), 0);
    }

    // Show what was pulled.
    if !args.mode.is_machine() {
        eprintln!(
            "  Fetched {} file(s) in {:.1}s",
            changed_files.len(),
            pull_elapsed.as_secs_f64()
        );
    }

    if args.no_hydrate || !args.url.starts_with("crab://") {
        if !args.mode.is_machine() {
            eprintln!(
                "{}",
                style.ok(&format!(
                    "Pull complete ({} file(s) updated, {:.1}s)",
                    changed_files.len(),
                    pull_elapsed.as_secs_f64()
                ))
            );
        }
        return args.finish(changed_files.len(), 0);
    }

    let mut config = Config::resolve_for_repo(&repo_root)?;
    // A different storage remote in crab.toml must not supply this pull.
    config.remote_url = Some(args.url.clone());
    let hydration_plan = pull_hydration_plan(&config)?;
    let filter = match hydration_plan {
        PullHydrationPlan::Skip(reason) => {
            if !args.mode.is_machine() {
                eprintln!(
                    "{}",
                    style.ok(&format!(
                        "Pull complete ({} file(s) updated, hydration skipped: {}, {:.1}s)",
                        changed_files.len(),
                        reason,
                        pull_elapsed.as_secs_f64()
                    ))
                );
            }
            return args.finish(changed_files.len(), 0);
        }
        PullHydrationPlan::All => None,
        PullHydrationPlan::Filtered(ref filter) => Some(filter),
    };

    // Phase 2: hydrate newly-fetched pointers matching filter
    let pointers = find_hydration_candidates(&repo_root, &changed_files, filter, cancel)?;

    if pointers.is_empty() {
        if !args.mode.is_machine() {
            eprintln!(
                "{}",
                style.ok(&format!(
                    "Pull complete ({} file(s) updated, no pointers to hydrate, {:.1}s)",
                    changed_files.len(),
                    pull_elapsed.as_secs_f64()
                ))
            );
        }
        return args.finish(changed_files.len(), 0);
    }

    if !args.mode.is_machine() {
        eprintln!("  Hydrating {} file(s)\u{2026}", pointers.len());
    }

    // Git selected concrete files, not patterns. Keep their pointer identities
    // with literal paths so hydration cannot expand the inventory to siblings.
    let hydrated =
        crate::cmd::hydrate::hydrate_selected(&repo_root, pointers, &config, args.mode, cancel)
            .await?;

    let total_elapsed = start.elapsed();
    if !args.mode.is_machine() {
        eprintln!(
            "{}",
            style.ok(&format!(
                "Pull complete ({} file(s) updated, {} hydrated, {:.1}s)",
                changed_files.len(),
                hydrated.hydrated,
                total_elapsed.as_secs_f64()
            ))
        );
    }

    args.finish(changed_files.len(), hydrated.hydrated)
}

enum PullHydrationPlan {
    Skip(&'static str),
    All,
    Filtered(PatternFilter),
}

fn pull_hydration_plan(config: &Config) -> Result<PullHydrationPlan> {
    if !config.checkout.lazy {
        return Ok(PullHydrationPlan::All);
    }

    if !config.hydrate.auto {
        return Ok(PullHydrationPlan::Skip("lazy checkout"));
    }

    if config.hydrate.include.is_empty() {
        return Ok(PullHydrationPlan::Skip("no auto-hydrate patterns"));
    }

    let filter = build_filter(&config.hydrate.include, &config.hydrate.exclude)?;
    Ok(PullHydrationPlan::Filtered(filter))
}

/// Find pointer files among the changed files that are candidates for hydration.
fn find_hydration_candidates(
    root: &Path,
    changed_files: &[String],
    filter: Option<&PatternFilter>,
    cancel: &CancellationToken,
) -> Result<Vec<PointerCandidate>> {
    let mut pointers = Vec::new();

    for file in changed_files {
        check_cancelled(cancel)?;
        if let Some(filter) = filter
            && !filter.matches(file)
        {
            continue;
        }

        let path = root.join(file);
        match std::fs::symlink_metadata(&path) {
            Ok(metadata) if !metadata.is_file() => continue,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
            Ok(_) => {}
        }
        if let Some(candidate) = PointerCandidate::from_path(path)? {
            pointers.push(candidate);
        }
    }

    Ok(pointers)
}

#[cfg(test)]
mod tests;
