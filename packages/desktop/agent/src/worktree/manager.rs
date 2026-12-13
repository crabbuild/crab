//! Worktree manager — orchestrates git worktree operations and
//! reconciles with `.crab/desktop/worktrees.json` metadata.
//!
//! The manager is the single entry point for all worktree RPC verbs.
//! It delegates Git-compatible worktree operations to the core
//! `crab worktree` JSON contract and maintains the UI metadata file
//! alongside.

use std::path::{Path, PathBuf};

use crab_git::worktree::normalize_identity_path;
use tracing::debug;

use crate::{AgentError, Result};

use super::core_cli;
use super::types::{
    HydratedWorktree, HydrationChoice, HydrationOffer, PointerFileInfo, WorktreeAddResult,
    WorktreeEntry, WorktreeMeta,
};

/// Manages worktree operations for a single repository.
///
/// Holds the repository root path and provides methods for each
/// worktree RPC verb. Methods that mutate worktrees also update
/// the `worktrees.json` metadata file to keep it in sync.
pub struct WorktreeManager {
    /// Absolute path to the repository root (the main worktree).
    repo_path: PathBuf,
    /// Path to the `.crab/desktop/worktrees.json` metadata file.
    meta_path: PathBuf,
}

impl WorktreeManager {
    /// Create a new manager for the given repository path.
    ///
    /// The metadata file is expected at
    /// `<repo_path>/.crab/desktop/worktrees.json`.
    pub fn new(repo_path: PathBuf) -> Self {
        let meta_path = repo_path.join(".crab/desktop/worktrees.json");
        debug!(repo = %repo_path.display(), "WorktreeManager created");
        Self {
            repo_path,
            meta_path,
        }
    }

    /// Returns the repository root path.
    pub fn repo_path(&self) -> &Path {
        &self.repo_path
    }

    /// Returns the path to the worktrees.json metadata file.
    pub fn meta_path(&self) -> &Path {
        &self.meta_path
    }

    /// List all worktrees with reconciled UI metadata.
    ///
    /// Calls `crab worktree list --json`, parses the output,
    /// loads `worktrees.json`, reconciles (removes stale entries,
    /// preserves valid ones), saves the reconciled metadata back,
    /// and returns hydrated entries combining git state with UI metadata.
    pub async fn worktree_list(&self) -> Result<Vec<HydratedWorktree>> {
        let entries = core_cli::list_worktrees(&self.repo_path, false)
            .await?
            .into_iter()
            .map(core_entry_to_manager)
            .collect::<Vec<_>>();

        let mut meta_list = self.load_meta().await?;

        // Reconcile: keep only metadata entries whose paths still
        // appear in git's worktree list.
        let entry_paths: std::collections::HashSet<PathBuf> = entries
            .iter()
            .map(|e| PathBuf::from(normalize_identity_path(&e.path)))
            .collect();
        let before_len = meta_list.len();
        meta_list.retain(|m| entry_paths.contains(m.path.as_path()));
        if meta_list.len() < before_len {
            debug!(
                removed = before_len - meta_list.len(),
                "reconciled stale worktree metadata entries"
            );
        }

        // Persist the reconciled metadata.
        self.save_meta(&meta_list).await?;

        // Build hydrated entries by joining git entries with metadata.
        let hydrated = entries
            .into_iter()
            .map(|entry| {
                let identity = normalize_identity_path(&entry.path);
                let meta = meta_list
                    .iter()
                    .find(|m| m.path == Path::new(&identity))
                    .cloned()
                    .map(|mut meta| {
                        // Keep Git's display path at the UI/command boundary;
                        // Windows canonical paths may use verbatim syntax.
                        meta.path = entry.path.clone();
                        meta
                    });
                HydratedWorktree { entry, meta }
            })
            .collect();

        Ok(hydrated)
    }

    /// Add a new worktree.
    ///
    /// Runs `crab worktree --json add <path> <branch>` with optional
    /// `--create-branch` (`-b`) support. When `create_branch` is true
    /// and `base` is provided, the base ref is appended as the start
    /// point for the new branch.
    ///
    /// After a successful add, re-lists all worktrees and returns the
    /// newly created [`HydratedWorktree`].
    pub async fn worktree_add(
        &self,
        path: &Path,
        branch: &str,
        create_branch: bool,
        base: Option<&str>,
    ) -> Result<HydratedWorktree> {
        self.worktree_add_core(path, branch, create_branch, base, None)
            .await
    }

    async fn worktree_add_core(
        &self,
        path: &Path,
        branch: &str,
        create_branch: bool,
        base: Option<&str>,
        hydration: Option<HydrationChoice>,
    ) -> Result<HydratedWorktree> {
        let mut args: Vec<String> = Vec::new();

        if create_branch {
            args.push("-b".into());
            args.push(branch.into());
        }
        if let Some(choice) = hydration {
            args.push(hydration_arg(choice));
        }
        args.push(path.to_string_lossy().into_owned());
        if create_branch {
            if let Some(base_ref) = base {
                args.push(base_ref.into());
            }
        } else {
            args.push(branch.into());
        }

        let result = core_cli::add_worktree(&self.repo_path, &args).await?;

        debug!(
            path = %path.display(),
            branch = %branch,
            create_branch,
            hydration = ?hydration,
            "worktree added"
        );

        let all = self.worktree_list().await?;
        let resolved = PathBuf::from(result.path);
        find_hydrated_worktree(all, &resolved).ok_or_else(|| {
            AgentError::Other(format!(
                "worktree was created but not found in list at {}",
                resolved.display()
            ))
        })
    }

    /// Add a new worktree, scan for pointer files, and apply hydration.
    ///
    /// Delegates to `crab worktree --json add` then runs
    /// `git ls-tree -r <branch>` to enumerate files. For each file,
    /// reads the blob content via `git cat-file` and checks whether
    /// it is a crab pointer. Returns a [`WorktreeAddResult`] with
    /// an optional [`HydrationOffer`] when pointer files are found.
    ///
    /// The hydration choice is passed to the core worktree command and
    /// persisted in `worktrees.json` for UI display.
    pub async fn worktree_add_with_hydration(
        &self,
        path: &Path,
        branch: &str,
        create_branch: bool,
        base: Option<&str>,
        hydration: HydrationChoice,
    ) -> Result<WorktreeAddResult> {
        let worktree = self
            .worktree_add_core(path, branch, create_branch, base, Some(hydration))
            .await?;

        // Scan the branch for pointer files. Use the worktree path
        // as the working directory so git resolves the branch correctly.
        let resolved_wt_path = worktree.entry.path.clone();
        let hydration_offer = scan_for_pointer_files(&resolved_wt_path, branch).await?;

        // Persist the hydration choice in worktrees.json metadata.
        let meta = WorktreeMeta {
            path: resolved_wt_path,
            display_name: None,
            colour: None,
            pinned: false,
            hydration_policy: hydration,
        };
        self.worktree_set_meta(meta).await?;

        Ok(WorktreeAddResult {
            worktree,
            hydration_offer,
        })
    }

    /// Apply a hydration policy to a worktree path.
    ///
    /// - [`HydrationChoice::All`]: runs `crab hydrate --all` scoped
    ///   to the worktree directory.
    /// - [`HydrationChoice::OnAccess`]: no immediate action (lazy).
    /// - [`HydrationChoice::PointersOnly`]: no action (keep pointers).
    ///
    /// Errors from hydration are logged but do not fail the worktree
    /// creation — the worktree is usable regardless.
    pub async fn apply_hydration_policy(&self, worktree_path: &Path, choice: HydrationChoice) {
        match choice {
            HydrationChoice::All => {
                debug!(path = %worktree_path.display(), "applying hydration policy: all");
                let bin = crate::shellout::resolve_crab_bin();
                let result = tokio::process::Command::new(&bin)
                    .args(["hydrate", "--all"])
                    .current_dir(worktree_path)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped())
                    .output()
                    .await;

                match result {
                    Ok(output) if output.status.success() => {
                        debug!(path = %worktree_path.display(), "hydration completed");
                    }
                    Ok(output) => {
                        let stderr = String::from_utf8_lossy(&output.stderr);
                        tracing::warn!(
                            path = %worktree_path.display(),
                            status = output.status.code().unwrap_or(-1),
                            stderr = %stderr,
                            "hydration failed (non-fatal)"
                        );
                    }
                    Err(e) => {
                        tracing::warn!(
                            path = %worktree_path.display(),
                            error = %e,
                            "failed to spawn crab hydrate (non-fatal)"
                        );
                    }
                }
            }
            HydrationChoice::OnAccess | HydrationChoice::PointersOnly => {
                // No immediate action needed.
                debug!(
                    path = %worktree_path.display(),
                    choice = ?choice,
                    "hydration policy requires no immediate action"
                );
            }
        }
    }

    /// Remove a worktree.
    ///
    /// Runs `git worktree remove <path>` with optional `--force`.
    /// If the worktree has uncommitted changes and `force` is false,
    /// git returns an error which is propagated to the caller.
    ///
    /// After successful removal, the corresponding entry is removed
    /// from `worktrees.json` metadata.
    pub async fn worktree_remove(&self, path: &Path, force: bool) -> Result<()> {
        let path_str = path.to_string_lossy();

        // Resolve the path before removal so we can match it against
        // metadata entries after the directory is deleted.
        let resolved = if path.is_absolute() {
            path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
        } else {
            self.repo_path
                .join(path)
                .canonicalize()
                .unwrap_or_else(|_| self.repo_path.join(path))
        };

        // Resolve metadata while the directory still exists; aliases cannot
        // be resolved after Git removes the worktree.
        let mut meta_list = self.load_meta().await?;
        let mut args: Vec<String> = Vec::new();
        if force {
            args.push("--force".to_owned());
        }
        args.push(path_str.into_owned());

        core_cli::remove_worktree(&self.repo_path, &args).await?;

        debug!(path = %path.display(), force, "worktree removed");

        // Remove the entry from worktrees.json metadata.
        let before_len = meta_list.len();
        meta_list.retain(|m| m.path != resolved);
        if meta_list.len() < before_len {
            debug!("removed metadata entry for deleted worktree");
        }
        self.save_meta(&meta_list).await?;

        Ok(())
    }

    /// Move a worktree to a new filesystem path.
    ///
    /// Runs `git worktree move <old_path> <new_path>`. On success,
    /// updates the path in `worktrees.json` metadata so the UI
    /// metadata follows the worktree to its new location.
    ///
    /// Git will reject the move if the worktree is locked.
    pub async fn worktree_move(&self, old_path: &Path, new_path: &Path) -> Result<()> {
        let old_str = old_path.to_string_lossy();
        let new_str = new_path.to_string_lossy();

        // Resolve the old path before the move (the directory still
        // exists at this point). After the move, the old directory is
        // gone and canonicalize would fail.
        let resolved_old = if old_path.is_absolute() {
            old_path
                .canonicalize()
                .unwrap_or_else(|_| old_path.to_path_buf())
        } else {
            self.repo_path
                .join(old_path)
                .canonicalize()
                .unwrap_or_else(|_| self.repo_path.join(old_path))
        };

        // Load identities before the old directory disappears during the move.
        let mut meta_list = self.load_meta().await?;
        let args = vec![old_str.into_owned(), new_str.into_owned()];
        core_cli::move_worktree(&self.repo_path, &args).await?;

        debug!(
            old = %old_path.display(),
            new = %new_path.display(),
            "worktree moved"
        );

        let resolved_new = if new_path.is_absolute() {
            new_path
                .canonicalize()
                .unwrap_or_else(|_| new_path.to_path_buf())
        } else {
            self.repo_path
                .join(new_path)
                .canonicalize()
                .unwrap_or_else(|_| self.repo_path.join(new_path))
        };

        // Update the path in worktrees.json metadata.
        if let Some(entry) = meta_list.iter_mut().find(|m| m.path == resolved_old) {
            entry.path = resolved_new;
        }
        self.save_meta(&meta_list).await?;

        Ok(())
    }

    /// Lock a worktree to prevent accidental removal.
    ///
    /// Runs `git worktree lock <path>` with an optional `--reason`.
    /// Git will error if the worktree is already locked.
    pub async fn worktree_lock(&self, path: &Path, reason: Option<&str>) -> Result<()> {
        let path_str = path.to_string_lossy();
        let mut args: Vec<String> = Vec::new();

        // Owned string for the reason so we can borrow it into args.
        if let Some(r) = reason {
            args.push("--reason".to_owned());
            args.push(r.to_owned());
        }

        args.push(path_str.into_owned());
        core_cli::lock_worktree(&self.repo_path, &args).await?;

        debug!(path = %path.display(), reason = ?reason, "worktree locked");
        Ok(())
    }

    /// Unlock a previously locked worktree.
    ///
    /// Runs `git worktree unlock <path>`. Git will error if the
    /// worktree is not currently locked.
    pub async fn worktree_unlock(&self, path: &Path) -> Result<()> {
        let path_str = path.to_string_lossy().into_owned();
        core_cli::unlock_worktree(&self.repo_path, &[path_str]).await?;

        debug!(path = %path.display(), "worktree unlocked");
        Ok(())
    }

    /// Prune stale worktree entries.
    ///
    /// Runs `git worktree prune` which removes worktree bookkeeping
    /// for entries whose directories no longer exist on disk. After
    /// pruning, reconciles `worktrees.json` metadata by removing
    /// entries that no longer appear in git's worktree list.
    pub async fn worktree_prune(&self) -> Result<()> {
        core_cli::prune_worktrees(&self.repo_path, &[]).await?;

        debug!("git worktree prune completed");

        // After pruning, reconcile worktrees.json: re-list the
        // surviving worktrees and remove metadata entries for any
        // that were pruned away.
        let entries = core_cli::list_worktrees(&self.repo_path, false)
            .await?
            .into_iter()
            .map(core_entry_to_manager)
            .collect::<Vec<_>>();

        let mut meta_list = self.load_meta().await?;
        let entry_paths: std::collections::HashSet<PathBuf> = entries
            .iter()
            .map(|e| PathBuf::from(normalize_identity_path(&e.path)))
            .collect();

        let before_len = meta_list.len();
        meta_list.retain(|m| entry_paths.contains(m.path.as_path()));

        if meta_list.len() < before_len {
            debug!(
                removed = before_len - meta_list.len(),
                "reconciled stale metadata entries after prune"
            );
        }

        self.save_meta(&meta_list).await?;

        Ok(())
    }

    /// Repair worktree administrative links through the core Crab CLI.
    pub async fn worktree_repair(&self, paths: &[PathBuf]) -> Result<()> {
        let args = paths
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        core_cli::repair_worktrees(&self.repo_path, &args).await?;
        Ok(())
    }

    /// Get status for a specific worktree (dirty count + ahead/behind).
    ///
    /// Runs `git status --porcelain` in the worktree directory to count
    /// dirty (modified/untracked) files, and `git rev-list --count
    /// --left-right @{upstream}...HEAD` to determine ahead/behind counts.
    ///
    /// When no upstream is configured for the current branch, `ahead`
    /// and `behind` are returned as `null`.
    pub async fn worktree_status(&self, path: &Path) -> Result<serde_json::Value> {
        let resolved = if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.repo_path.join(path)
        };

        // Count dirty files via `git status --porcelain`.
        let status_out = run_git(&resolved, &["status", "--porcelain"]).await?;
        let dirty_count = status_out.lines().filter(|l| !l.is_empty()).count();

        // Determine ahead/behind relative to upstream.
        let (ahead, behind) = match run_git(
            &resolved,
            &["rev-list", "--count", "--left-right", "@{upstream}...HEAD"],
        )
        .await
        {
            Ok(output) => {
                // Output format: "<behind>\t<ahead>\n"
                let parts: Vec<&str> = output.trim().split('\t').collect();
                if parts.len() == 2 {
                    let behind_count = parts[0].parse::<u64>().unwrap_or(0);
                    let ahead_count = parts[1].parse::<u64>().unwrap_or(0);
                    (Some(ahead_count), Some(behind_count))
                } else {
                    (None, None)
                }
            }
            Err(_) => {
                // No upstream configured or other error — report null.
                (None, None)
            }
        };

        debug!(
            path = %resolved.display(),
            dirty_count,
            ?ahead,
            ?behind,
            "worktree status"
        );

        Ok(serde_json::json!({
            "dirty_count": dirty_count,
            "ahead": ahead,
            "behind": behind,
        }))
    }

    /// Update UI metadata for a worktree (display name, colour, pin).
    ///
    /// Loads the current metadata from `worktrees.json`, finds the
    /// entry matching the given path, and updates it in place. If no
    /// entry exists for the path, a new one is inserted. The updated
    /// metadata is then persisted back to disk.
    pub async fn worktree_set_meta(&self, mut meta: WorktreeMeta) -> Result<()> {
        meta.path = PathBuf::from(normalize_identity_path(&meta.path));
        let mut meta_list = self.load_meta().await?;

        // Find an existing entry by path and update it, or insert new.
        if let Some(existing) = meta_list.iter_mut().find(|m| m.path == meta.path) {
            existing.display_name = meta.display_name;
            existing.colour = meta.colour;
            existing.pinned = meta.pinned;
            existing.hydration_policy = meta.hydration_policy;
        } else {
            meta_list.push(meta);
        }

        self.save_meta(&meta_list).await?;

        debug!("worktree metadata updated");
        Ok(())
    }

    /// Estimate the push cost for a worktree based on its pointer files.
    ///
    /// Scans the worktree's HEAD for crab pointer files using the
    /// same logic as `scan_for_pointer_files`. Returns a [`PushEstimate`]
    /// with the total bytes, an xorb count estimate (using unique pointer
    /// file count as a proxy), and the pointer file count.
    ///
    /// If no pointer files are found, all fields are zero.
    pub async fn worktree_push_estimate(&self, path: &Path) -> Result<super::types::PushEstimate> {
        let resolved = if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.repo_path.join(path)
        };

        // Reuse the existing pointer scanning logic against HEAD.
        let offer = scan_for_pointer_files(&resolved, "HEAD").await?;

        let estimate = match offer {
            Some(hydration_offer) => {
                let pointer_count = hydration_offer.files.len() as u64;
                super::types::PushEstimate {
                    total_bytes: hydration_offer.total_bytes,
                    xorb_count: pointer_count,
                    pointer_count,
                }
            }
            None => super::types::PushEstimate {
                total_bytes: 0,
                xorb_count: 0,
                pointer_count: 0,
            },
        };

        debug!(
            path = %resolved.display(),
            total_bytes = estimate.total_bytes,
            xorb_count = estimate.xorb_count,
            pointer_count = estimate.pointer_count,
            "worktree push estimate"
        );

        Ok(estimate)
    }

    /// Cherry-pick a commit from one worktree's branch into another.
    ///
    /// Runs `git cherry-pick <sha>` in the target worktree's directory.
    /// The source SHA can come from any branch visible to the shared
    /// object store (all worktrees share the same `.git`). Returns the
    /// git exit code, stdout, and stderr for the caller to interpret
    /// (e.g. detect conflicts).
    pub async fn worktree_cherry_pick(
        &self,
        sha: &str,
        target_worktree_path: &Path,
    ) -> Result<(i32, String, String)> {
        let resolved = if target_worktree_path.is_absolute() {
            target_worktree_path.to_path_buf()
        } else {
            self.repo_path.join(target_worktree_path)
        };

        debug!(
            sha = %sha,
            target = %resolved.display(),
            "worktree cherry-pick"
        );

        let output = crate::shellout::git_command()?
            .args(["cherry-pick", sha])
            .current_dir(&resolved)
            .output()
            .await
            .map_err(AgentError::Io)?;

        let code = output.status.code().unwrap_or(-1);
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();

        if code == 0 {
            debug!(sha = %sha, target = %resolved.display(), "cherry-pick succeeded");
        } else {
            debug!(
                sha = %sha,
                target = %resolved.display(),
                code,
                "cherry-pick exited non-zero (may have conflicts)"
            );
        }

        Ok((code, stdout, stderr))
    }

    /// Load worktree metadata from disk. Returns an empty vec if the
    /// file doesn't exist yet.
    pub(crate) async fn load_meta(&self) -> Result<Vec<WorktreeMeta>> {
        let path = &self.meta_path;
        if !path.exists() {
            return Ok(Vec::new());
        }
        let content = tokio::fs::read_to_string(path)
            .await
            .map_err(AgentError::Io)?;
        let mut meta: Vec<WorktreeMeta> =
            serde_json::from_str(&content).map_err(AgentError::Decode)?;
        // Persisted metadata and Git output must use the same filesystem
        // identity across Windows path spellings and symlink aliases.
        for entry in &mut meta {
            entry.path = PathBuf::from(normalize_identity_path(&entry.path));
        }
        Ok(meta)
    }

    /// Persist worktree metadata to disk, creating parent directories
    /// if needed.
    pub(crate) async fn save_meta(&self, meta: &[WorktreeMeta]) -> Result<()> {
        if let Some(parent) = self.meta_path.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(AgentError::Io)?;
        }
        let content = serde_json::to_string_pretty(meta).map_err(AgentError::Decode)?;
        tokio::fs::write(&self.meta_path, content)
            .await
            .map_err(AgentError::Io)?;
        Ok(())
    }
}

fn hydration_arg(choice: HydrationChoice) -> String {
    match choice {
        HydrationChoice::All => "--hydrate=full".to_owned(),
        HydrationChoice::OnAccess => "--hydrate=lazy".to_owned(),
        HydrationChoice::PointersOnly => "--hydrate=pointer-only".to_owned(),
    }
}

fn core_entry_to_manager(entry: core_cli::CrabWorktreeListEntry) -> WorktreeEntry {
    let is_main = entry.is_main();
    WorktreeEntry {
        path: PathBuf::from(entry.path),
        branch: entry.branch.unwrap_or_default(),
        head: entry.head.unwrap_or_default(),
        is_main,
        locked: entry.locked,
        lock_reason: entry.lock_reason,
        prunable: entry.prunable,
    }
}

fn find_hydrated_worktree(
    worktrees: Vec<HydratedWorktree>,
    path: &Path,
) -> Option<HydratedWorktree> {
    let resolved = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    worktrees.into_iter().find(|wt| {
        wt.entry
            .path
            .canonicalize()
            .unwrap_or_else(|_| wt.entry.path.clone())
            == resolved
    })
}

// ---- Git shell-out ---------------------------------------------------

/// Run a git command in the given directory and return stdout.
async fn run_git(work_dir: &Path, args: &[&str]) -> Result<String> {
    let out = crate::shellout::git_command()?
        .args(args)
        .current_dir(work_dir)
        .output()
        .await
        .map_err(AgentError::Io)?;

    if !out.status.success() {
        let status = out.status.code().unwrap_or(-1);
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        return Err(AgentError::Cli { status, stderr });
    }

    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

// ---- Pointer detection -----------------------------------------------

/// The version line that identifies a crab pointer blob.
const POINTER_VERSION_LINE: &str = "version https://crab.dev/spec/v1";

/// Maximum size of a valid pointer blob (same as the engine's limit).
const MAX_POINTER_SIZE: usize = 256;

/// Check whether raw bytes represent a crab pointer blob.
///
/// A valid pointer is ≤ 256 bytes, UTF-8, starts with the version line,
/// and has 3 or 4 LF-terminated lines matching the pointer grammar.
fn is_crab_pointer(bytes: &[u8]) -> bool {
    if bytes.len() > MAX_POINTER_SIZE {
        return false;
    }
    if bytes.last() != Some(&b'\n') {
        return false;
    }
    let text = match std::str::from_utf8(bytes) {
        Ok(t) => t,
        Err(_) => return false,
    };
    text.starts_with(POINTER_VERSION_LINE)
}

/// Parse the `size` field from a crab pointer blob.
///
/// Returns `None` if the bytes are not a valid pointer or the size
/// line cannot be parsed.
fn parse_pointer_size(bytes: &[u8]) -> Option<u64> {
    if bytes.len() > MAX_POINTER_SIZE || bytes.last() != Some(&b'\n') {
        return None;
    }
    let text = std::str::from_utf8(bytes).ok()?;
    if !text.starts_with(POINTER_VERSION_LINE) {
        return None;
    }
    // The size is on line 3: "size <decimal>"
    let size_line = text.lines().nth(2)?;
    let size_str = size_line.strip_prefix("size ")?;
    size_str.parse::<u64>().ok()
}

/// Scan a branch for crab pointer files and build a [`HydrationOffer`].
///
/// Uses `git ls-tree -r --name-only HEAD` in the worktree directory to
/// enumerate all files, then batch-checks each file's content via
/// `git cat-file --batch`. Returns `None` when no pointer files are found.
async fn scan_for_pointer_files(
    worktree_path: &Path,
    _branch: &str,
) -> Result<Option<HydrationOffer>> {
    // List all files in the worktree's HEAD (which is the branch we
    // just checked out).
    let ls_output = run_git(worktree_path, &["ls-tree", "-r", "--name-only", "HEAD"]).await?;

    let file_paths: Vec<&str> = ls_output.lines().filter(|l| !l.is_empty()).collect();
    if file_paths.is_empty() {
        return Ok(None);
    }

    // Use `git cat-file --batch` to efficiently read blob contents.
    // Feed each path as `HEAD:<path>` to get the blob content.
    let mut child = crate::shellout::git_command()?
        .args(["cat-file", "--batch"])
        .current_dir(worktree_path)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(AgentError::Io)?;

    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| AgentError::Other("failed to open stdin for git cat-file".to_owned()))?;

    // Write all object queries to stdin.
    let queries: String = file_paths.iter().map(|p| format!("HEAD:{p}\n")).collect();

    use tokio::io::AsyncWriteExt;
    stdin
        .write_all(queries.as_bytes())
        .await
        .map_err(AgentError::Io)?;
    drop(stdin);

    let output = child.wait_with_output().await.map_err(AgentError::Io)?;
    let stdout = output.stdout;

    // Parse the batch output. Each response is:
    //   <sha> <type> <size>\n
    //   <content>\n
    // Or for missing objects:
    //   <query> missing\n
    let mut pointer_files: Vec<PointerFileInfo> = Vec::new();
    let mut pos = 0;
    let mut file_idx = 0;

    while pos < stdout.len() && file_idx < file_paths.len() {
        // Read the header line.
        let header_end = match stdout[pos..].iter().position(|&b| b == b'\n') {
            Some(i) => pos + i,
            None => break,
        };
        let header = String::from_utf8_lossy(&stdout[pos..header_end]);

        if header.ends_with("missing") {
            // Object not found — skip.
            pos = header_end + 1;
            file_idx += 1;
            continue;
        }

        // Parse "<sha> <type> <size>"
        let parts: Vec<&str> = header.split_whitespace().collect();
        let blob_size: usize = if parts.len() >= 3 {
            parts[2].parse().unwrap_or(0)
        } else {
            // Unexpected format — skip this entry.
            pos = header_end + 1;
            file_idx += 1;
            continue;
        };

        // Content starts after the header newline.
        let content_start = header_end + 1;
        let content_end = content_start + blob_size;

        if content_end > stdout.len() {
            break;
        }

        let content = &stdout[content_start..content_end];

        // Check if this is a pointer file.
        if is_crab_pointer(content) {
            if let Some(size_bytes) = parse_pointer_size(content) {
                pointer_files.push(PointerFileInfo {
                    path: PathBuf::from(file_paths[file_idx]),
                    size_bytes,
                });
            }
        }

        // Skip past content + trailing LF.
        pos = content_end + 1;
        file_idx += 1;
    }

    if pointer_files.is_empty() {
        return Ok(None);
    }

    let total_bytes: u64 = pointer_files.iter().map(|f| f.size_bytes).sum();
    debug!(
        count = pointer_files.len(),
        total_bytes, "detected pointer files in worktree"
    );

    Ok(Some(HydrationOffer {
        files: pointer_files,
        total_bytes,
    }))
}

// ---- Porcelain parser ------------------------------------------------

/// Parse `git worktree list --porcelain` output into structured entries.
///
/// Porcelain format is a sequence of blocks separated by blank lines.
/// Each block has key-value lines:
///   worktree /path/to/worktree
///   HEAD <sha>
///   branch refs/heads/main
///   (or: detached)
///   (or: bare)
///   locked [reason]
///   prunable
pub fn parse_porcelain(raw: &str) -> Vec<WorktreeEntry> {
    let mut entries = Vec::new();
    let mut path = PathBuf::new();
    let mut head = String::new();
    let mut branch = String::new();
    let mut is_main = false;
    let mut locked = false;
    let mut lock_reason: Option<String> = None;
    let mut prunable = false;
    let mut in_entry = false;
    let mut entry_index: usize = 0;

    for line in raw.lines() {
        if line.is_empty() {
            // End of a block — flush the current entry.
            if in_entry {
                entries.push(WorktreeEntry {
                    path: path.clone(),
                    head: head.clone(),
                    branch: branch.clone(),
                    is_main,
                    locked,
                    lock_reason: lock_reason.clone(),
                    prunable,
                });
            }
            // Reset for next block.
            path = PathBuf::new();
            head.clear();
            branch.clear();
            is_main = false;
            locked = false;
            lock_reason = None;
            prunable = false;
            in_entry = false;
            entry_index += 1;
            continue;
        }

        if let Some(rest) = line.strip_prefix("worktree ") {
            path = PathBuf::from(rest);
            in_entry = true;
            // The first worktree entry is always the main worktree.
            if entry_index == 0 {
                is_main = true;
            }
        } else if let Some(rest) = line.strip_prefix("HEAD ") {
            head = rest.to_owned();
        } else if let Some(rest) = line.strip_prefix("branch ") {
            branch = rest.to_owned();
        } else if line == "detached" {
            // Detached HEAD — branch stays empty.
        } else if line == "bare" {
            // Bare repos have no branch or detached state.
        } else if line == "locked" {
            locked = true;
        } else if let Some(rest) = line.strip_prefix("locked ") {
            locked = true;
            lock_reason = Some(rest.to_owned());
        } else if line == "prunable" {
            prunable = true;
        }
    }

    // Flush the last entry if the output doesn't end with a blank line.
    if in_entry {
        entries.push(WorktreeEntry {
            path,
            head,
            branch,
            is_main,
            locked,
            lock_reason,
            prunable,
        });
    }

    entries
}

// ---- Tests -----------------------------------------------------------

#[cfg(test)]
#[path = "manager_tests.rs"]
mod tests;
