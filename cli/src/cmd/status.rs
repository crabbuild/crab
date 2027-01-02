//! `crab storage status` — report hydration state of the working tree.
//!
//! Walks the working tree, identifies crab-tracked files via
//! `.gitattributes` `filter=crab` entries, and reports summary
//! statistics: total tracked files, pointer (unhydrated) count/size,
//! and hydrated count/size.
//!
//! The unified view merges git working-tree state (staged, unstaged,
//! untracked) with crab hydration state (pointer, hydrated, modified)
//! into a single combined output.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::tracked;
use crate::core::error::Result;
use crate::core::output::{OutputMode, emit_json};
use crate::core::style::CliStyle;

// ---------------------------------------------------------------------------
// Unified status types
// ---------------------------------------------------------------------------

/// Git working-tree state for a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum GitState {
    Staged,
    Unstaged,
    Untracked,
}

/// Crab hydration state for a tracked file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum CrabState {
    Pointer,
    Hydrated,
    Modified,
}

/// A unified status entry combining git and crab state.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct UnifiedEntry {
    pub path: String,
    pub git_state: Option<GitState>,
    pub crab_state: Option<CrabState>,
    pub size: u64,
}

/// Summary of crab-tracked file states.
#[derive(Debug, Clone, Default, Serialize, schemars::JsonSchema)]
pub struct CrabSummary {
    pub total_tracked: u64,
    pub pointer_count: u64,
    pub pointer_bytes: u64,
    pub hydrated_count: u64,
    pub hydrated_bytes: u64,
    pub modified_count: u64,
}

// ---------------------------------------------------------------------------
// Git porcelain v2 parsing
// ---------------------------------------------------------------------------

/// A raw entry parsed from `git status --porcelain=v2`.
#[derive(Debug)]
pub(crate) struct GitStatusEntry {
    pub(crate) path: String,
    pub(crate) state: GitState,
}

// With -z Git leaves paths unquoted, so Unicode names match the worktree walk.
// Rename/copy records carry an extra NUL-delimited source path.
fn parse_git_porcelain_v2(output: &str) -> Vec<GitStatusEntry> {
    let mut entries = Vec::new();
    let mut records = output.split_terminator('\0');
    while let Some(line) = records.next() {
        if let Some(path) = line.strip_prefix("? ") {
            entries.push(GitStatusEntry {
                path: path.to_owned(),
                state: GitState::Untracked,
            });
            continue;
        }
        let fields = match line.as_bytes().first() {
            Some(b'1') => 9,
            Some(b'2') => {
                records.next();
                10
            }
            Some(b'u') => 11,
            _ => continue,
        };
        let Some(path) = line.splitn(fields, ' ').nth(fields - 1) else {
            continue;
        };
        let Some(&[x, y]) = line.as_bytes().get(2..4) else {
            continue;
        };
        for (code, state) in [(x, GitState::Staged), (y, GitState::Unstaged)] {
            if !matches!(code, b'.' | b'?') {
                entries.push(GitStatusEntry {
                    path: path.to_owned(),
                    state,
                });
            }
        }
    }
    entries
}

fn run_git_status_porcelain_v2(root: &Path) -> Result<Vec<GitStatusEntry>> {
    let output = std::process::Command::new("git")
        .args(["status", "--porcelain=v2", "-z"])
        .current_dir(root)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .output()?;

    if !output.status.success() {
        // Not a git repo or git not available — return empty.
        return Ok(Vec::new());
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(parse_git_porcelain_v2(&stdout))
}

// ---------------------------------------------------------------------------
// Merge algorithm
// ---------------------------------------------------------------------------

/// Merge git status entries and crab hydration entries into unified entries.
///
/// Join on relative path: files appearing in both sources get a single
/// `UnifiedEntry` with both states populated.
pub(crate) fn merge_status(
    git_entries: Vec<GitStatusEntry>,
    crab_entries: &[(String, CrabState, u64)],
) -> (Vec<UnifiedEntry>, CrabSummary) {
    let mut map: BTreeMap<String, UnifiedEntry> = BTreeMap::new();

    // Insert git entries.
    for ge in git_entries {
        let entry = map.entry(ge.path.clone()).or_insert_with(|| UnifiedEntry {
            path: ge.path,
            git_state: None,
            crab_state: None,
            size: 0,
        });
        // If a file has both staged and unstaged changes, prefer staged
        // (it will appear in the staged section).
        if entry.git_state.is_none() || ge.state == GitState::Staged {
            entry.git_state = Some(ge.state);
        }
    }

    // Insert/merge crab entries.
    let mut summary = CrabSummary::default();
    for (path, crab_state, size) in crab_entries {
        summary.total_tracked += 1;
        match crab_state {
            CrabState::Pointer => {
                summary.pointer_count += 1;
                summary.pointer_bytes += size;
            }
            CrabState::Hydrated => {
                summary.hydrated_count += 1;
                summary.hydrated_bytes += size;
            }
            CrabState::Modified => {
                summary.modified_count += 1;
            }
        }

        let entry = map.entry(path.clone()).or_insert_with(|| UnifiedEntry {
            path: path.clone(),
            git_state: None,
            crab_state: None,
            size: 0,
        });
        entry.crab_state = Some(*crab_state);
        entry.size = *size;
    }

    (map.into_values().collect(), summary)
}

// ---------------------------------------------------------------------------
// Unified status rendering
// ---------------------------------------------------------------------------

/// Render unified status as grouped text output.
fn render_unified_text(entries: &[UnifiedEntry], summary: &CrabSummary, style: &CliStyle) {
    println!("{}", style.bold("Working tree"));
    println!(
        "  Tracked {}    Hydrated {}    Pointers {}    Modified {}",
        summary.total_tracked,
        summary.hydrated_count,
        summary.pointer_count,
        summary.modified_count
    );
    println!(
        "  {} hydrated    {} available to hydrate",
        format_bytes(summary.hydrated_bytes),
        format_bytes(summary.pointer_bytes)
    );

    for (group, title) in [
        (Some(GitState::Staged), "Staged"),
        (Some(GitState::Unstaged), "Unstaged"),
        (Some(GitState::Untracked), "Untracked"),
        (None, "Crab files"),
    ] {
        let rows = entries.iter().filter(|e| e.git_state == group);
        let count = rows.clone().count();
        if count == 0 {
            continue;
        }
        println!("\n{} ({count})", style.bold(title));
        for e in rows {
            if let Some(state) = e.crab_state {
                let label = match state {
                    CrabState::Hydrated => "hydrated",
                    CrabState::Modified => "modified",
                    CrabState::Pointer => "pointer",
                };
                println!(
                    "  {label:<9} {:>11}  {}",
                    format_bytes(e.size),
                    tracked::display_path(&e.path)
                );
            } else {
                println!("  {}", tracked::display_path(&e.path));
            }
        }
    }
    if summary.pointer_count > 0 {
        println!(
            "\n{}",
            style.dim("Run `crab hydrate <path>` to download a file.")
        );
    }
}

/// Render unified status in porcelain format with combined state codes.
///
/// Format: `<git_code><crab_code> <path>`
/// - git_code: S=staged, U=unstaged, ?=untracked, .=none
/// - crab_code: P=pointer, H=hydrated, M=modified, .=none
pub fn render_unified_porcelain(entries: &[UnifiedEntry]) {
    for entry in entries {
        let git_code = match entry.git_state {
            Some(GitState::Staged) => 'S',
            Some(GitState::Unstaged) => 'U',
            Some(GitState::Untracked) => '?',
            None => '.',
        };
        let crab_code = match entry.crab_state {
            Some(CrabState::Pointer) => 'P',
            Some(CrabState::Hydrated) => 'H',
            Some(CrabState::Modified) => 'M',
            None => '.',
        };
        println!(
            "{}{} {}",
            git_code,
            crab_code,
            tracked::display_path(&entry.path)
        );
    }
}

// ---------------------------------------------------------------------------
// Collect crab hydration entries from tree walk
// ---------------------------------------------------------------------------

fn classify(file: &tracked::File) -> (CrabState, u64) {
    if let Some(ptr) = &file.pointer {
        (CrabState::Pointer, ptr.size)
    } else if file.modified() {
        (CrabState::Modified, file.disk_size)
    } else {
        (CrabState::Hydrated, file.disk_size)
    }
}

fn collect_crab_entries(root: &Path) -> Result<Vec<(String, CrabState, u64)>> {
    let mut entries = Vec::new();
    tracked::walk(root, true, |path, file| {
        let (state, size) = classify(&file);
        entries.push((path.to_string_lossy().into_owned(), state, size));
    })?;
    Ok(entries)
}

/// Run the unified status command that merges git and crab state.
pub fn run_unified_status(porcelain: bool, mode: OutputMode) -> Result<()> {
    let cwd = std::env::current_dir()?;
    run_unified_status_in(&cwd, porcelain, mode)
}

/// Unified status implementation that accepts an explicit root directory.
pub fn run_unified_status_in(root: &Path, porcelain: bool, mode: OutputMode) -> Result<()> {
    // JSON has a stable hydration-only schema. It never needs Git status.
    if mode == OutputMode::Json {
        return run_status_in(root, porcelain, mode);
    }
    let git_entries = run_git_status_porcelain_v2(root)?;
    let crab_entries = collect_crab_entries(root)?;
    let (entries, summary) = merge_status(git_entries, &crab_entries);
    if porcelain {
        render_unified_porcelain(&entries);
    } else {
        render_unified_text(&entries, &summary, &CliStyle::resolve(mode));
    }
    Ok(())
}

/// Accumulated statistics from a working-tree scan.
#[derive(Debug, Default)]
struct StatusStats {
    /// Total number of crab-tracked files found.
    total_tracked: u64,
    /// Number of files still in pointer (unhydrated) state.
    pointer_count: u64,
    /// Sum of original file sizes for pointer files (from pointer metadata).
    pointer_size: u64,
    /// Number of hydrated files (full content present).
    hydrated_count: u64,
    /// Sum of on-disk sizes for hydrated files.
    hydrated_size: u64,
}

/// JSON payload for `crab storage status --json`.
#[derive(Serialize, schemars::JsonSchema)]
pub struct StatusPayload {
    total_tracked: u64,
    hydrated: u64,
    pointer: u64,
    modified: u64,
    files: Vec<StatusEntry>,
}

/// One file in the `StatusPayload.files` array.
#[derive(Serialize, schemars::JsonSchema)]
pub struct StatusEntry {
    path: String,
    state: String,
    bytes: u64,
}

/// Run the status command, printing a human-readable summary.
///
/// When `porcelain` is `true`, outputs machine-readable per-file lines
/// instead (one line per file: `P <path>`, `H <path>`, `M <path>`).
///
/// When `mode` is `Json`, collects per-file data and emits a
/// `StatusPayload` envelope.
///
/// # Errors
///
/// Returns [`CrabError::Io`] on filesystem failures.
pub fn run_status(porcelain: bool, mode: OutputMode) -> Result<()> {
    let cwd = std::env::current_dir()?;
    run_status_in(&cwd, porcelain, mode)
}

/// Status implementation that accepts an explicit root directory.
pub fn run_status_in(root: &Path, porcelain: bool, mode: OutputMode) -> Result<()> {
    let mut files = Vec::new();
    let mut modified = 0;
    let stats = scan_status(root, |path, state, bytes| {
        let (tag, name) = match state {
            CrabState::Pointer => ('P', "pointer"),
            CrabState::Hydrated => ('H', "hydrated"),
            CrabState::Modified => {
                modified += 1;
                ('M', "modified")
            }
        };
        if mode == OutputMode::Json {
            files.push(StatusEntry {
                path: path.to_string_lossy().into_owned(),
                state: name.to_owned(),
                bytes,
            });
        } else if porcelain {
            println!("{tag} {}", tracked::display_path(&path.to_string_lossy()));
        }
    })?;

    if mode == OutputMode::Json {
        emit_json(
            "status",
            "1.0",
            StatusPayload {
                total_tracked: stats.total_tracked,
                hydrated: stats.hydrated_count - modified,
                pointer: stats.pointer_count,
                modified,
                files,
            },
        )?;
    } else if !porcelain {
        print_summary(&stats);
        print_mirror_status(root)?;
    }
    Ok(())
}

fn scan_status(root: &Path, mut visit: impl FnMut(&Path, CrabState, u64)) -> Result<StatusStats> {
    let mut stats = StatusStats::default();
    tracked::walk(root, true, |path, file| {
        let (state, bytes) = classify(&file);
        stats.total_tracked += 1;
        if state == CrabState::Pointer {
            stats.pointer_count += 1;
            stats.pointer_size += bytes;
        } else {
            // The plain summary counts all resident bytes, including modified files.
            stats.hydrated_count += 1;
            stats.hydrated_size += bytes;
        }
        visit(path, state, bytes);
    })?;
    Ok(stats)
}

/// Format a byte count as a human-readable string (e.g. "1.23 GB").
fn format_bytes(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * KIB;
    const GIB: u64 = 1024 * MIB;
    const TIB: u64 = 1024 * GIB;

    if bytes >= TIB {
        format!("{:.2} TiB", bytes as f64 / TIB as f64)
    } else if bytes >= GIB {
        format!("{:.2} GiB", bytes as f64 / GIB as f64)
    } else if bytes >= MIB {
        format!("{:.2} MiB", bytes as f64 / MIB as f64)
    } else if bytes >= KIB {
        format!("{:.2} KiB", bytes as f64 / KIB as f64)
    } else {
        format!("{bytes} B")
    }
}

/// Print the human-readable status summary.
fn print_summary(stats: &StatusStats) {
    println!("Crab working tree status:");
    println!("  Tracked files:  {}", stats.total_tracked);
    println!(
        "  Pointer (lazy): {} ({})",
        stats.pointer_count,
        format_bytes(stats.pointer_size),
    );
    println!(
        "  Hydrated:       {} ({})",
        stats.hydrated_count,
        format_bytes(stats.hydrated_size),
    );
}

/// Print mirror status section if a [mirror] config is present in crab.toml.
fn print_mirror_status(root: &Path) -> Result<()> {
    use crate::core::project_config::ProjectConfig;

    let Some(config) = ProjectConfig::load_for_repo(root)? else {
        return Ok(());
    };

    let Some(mirror) = config.mirror else {
        return Ok(());
    };

    println!();
    println!("Mirror:");

    // Local status cannot prove provider reachability without turning a fast
    // working-tree command into a network operation. Report configuration and
    // the pre-push guard honestly; `crab mirror --check` owns remote integrity.
    let crab_url = std::process::Command::new("git")
        .args(["remote", "get-url", &mirror.crab_remote])
        .current_dir(root)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned());

    let status = match &crab_url {
        Some(url) => {
            // Check if the staging area has pending files.
            let staging_path = staging_path_for_status_root(root);
            let pending = if staging_path.exists() {
                // Count files in staging directory as a rough proxy for pending chunks.
                std::fs::read_dir(&staging_path)
                    .ok()
                    .map_or(0, |rd| rd.flatten().count())
            } else {
                0
            };

            if pending > 0 {
                println!("  Pending:  {pending} files pending push to crab remote");
            }

            let hook = crate::cmd::mirror::mirror_hook_status(root);
            format!("configured ({url}) | pre-push hook: {}", hook.state)
        }
        None => "unconfigured (crab remote not configured)".to_owned(),
    };

    println!(
        "  {} ↔ {} | {}",
        mirror.origin_remote, mirror.crab_remote, status
    );
    println!(
        "  Run `crab mirror <source> <destination> --check` for remote drift and pointer proof."
    );
    Ok(())
}

fn staging_path_for_status_root(root: &Path) -> PathBuf {
    crate::git::worktree::WorktreeContext::resolve_from_path(root).map_or_else(
        |_| root.join(".crab").join("staging"),
        |ctx| ctx.shared_staging_dir(),
    )
}

#[cfg(test)]
#[path = "status_tests.rs"]
mod tests;
