//! `crab why <file>` — explain a file's tracking and hydration state.
//!
//! Reports whether a file is crab-tracked (via `.gitattributes`
//! `filter=crab` rules), its current hydration state, and pointer
//! metadata when applicable.

use super::tracked::matches_pattern;
use std::path::Path;

use serde::Serialize;

use crate::core::error::{CrabError, Result};
use crate::core::output::{OutputMode, emit_json};
use crate::core::style::CliStyle;
use crab_types::pointer::hex_encode;

/// JSON schema name for `crab why --json` output.
pub const WHY_SCHEMA: &str = "why";

/// Result of the `why` analysis for a single file.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct WhyResult {
    pub path: String,
    pub tracked: bool,
    pub tracking_rule: Option<String>,
    pub hydration_state: Option<String>,
    pub pointer_metadata: Option<PointerInfo>,
    pub on_disk_size: Option<u64>,
    pub size_matches_pointer: Option<bool>,
}

/// Pointer metadata extracted from a pointer blob.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct PointerInfo {
    pub file_hash: String,
    pub original_size: u64,
    pub shard_hint: Option<String>,
}

#[derive(Debug)]
struct FileAnalysis {
    hydration_state: Option<&'static str>,
    pointer_metadata: Option<PointerInfo>,
    on_disk_size: Option<u64>,
    size_matches_pointer: Option<bool>,
}

/// Run the `why` command for a single file path.
pub fn run_why(file: &str, mode: OutputMode) -> Result<()> {
    let cwd = std::env::current_dir()?;
    let file_path = cwd.join(file);

    if !file_path.exists() {
        return Err(CrabError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("file not found: {file}"),
        )));
    }

    let rel_path = file_path.strip_prefix(&cwd).unwrap_or(file_path.as_path());

    let (tracked, tracking_rule) = check_tracking(&cwd, rel_path);

    let analysis = if tracked {
        analyze_file(&cwd, rel_path)?
    } else {
        FileAnalysis {
            hydration_state: None,
            pointer_metadata: None,
            on_disk_size: None,
            size_matches_pointer: None,
        }
    };

    let result = WhyResult {
        path: rel_path.to_string_lossy().into_owned(),
        tracked,
        tracking_rule,
        hydration_state: analysis.hydration_state.map(ToOwned::to_owned),
        pointer_metadata: analysis.pointer_metadata,
        on_disk_size: analysis.on_disk_size,
        size_matches_pointer: analysis.size_matches_pointer,
    };

    match mode {
        OutputMode::Json => {
            emit_json(WHY_SCHEMA, "1.0", &result)?;
        }
        _ => {
            render_text(&result, mode);
        }
    }

    Ok(())
}

/// Check whether a file is crab-tracked via `.gitattributes` rules.
///
/// Returns `(is_tracked, matching_rule)`.
fn check_tracking(root: &Path, rel_path: &Path) -> (bool, Option<String>) {
    let ga_path = root.join(".gitattributes");
    let Ok(content) = std::fs::read_to_string(&ga_path) else {
        return (false, None);
    };

    let rel_str = rel_path.to_string_lossy();

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if !trimmed
            .split_whitespace()
            .skip(1)
            .any(|attr| attr == "filter=crab")
        {
            continue;
        }

        // Extract the glob pattern (first whitespace-delimited token).
        let Some(pattern) = trimmed.split_whitespace().next() else {
            continue;
        };

        if matches_pattern(pattern, &rel_str) {
            return (true, Some(trimmed.to_owned()));
        }
    }

    (false, None)
}

/// Analyze a tracked file's hydration state and pointer metadata.
fn analyze_file(root: &Path, rel_path: &Path) -> Result<FileAnalysis> {
    let file = super::tracked::inspect_file(root, rel_path)?;
    let state = if file.pointer.is_some() {
        "pointer"
    } else if file.modified() {
        "modified"
    } else {
        "hydrated"
    };
    Ok(FileAnalysis {
        hydration_state: Some(state),
        pointer_metadata: file.pointer.map(|ptr| PointerInfo {
            file_hash: hex_encode(&ptr.file_hash),
            original_size: ptr.size,
            shard_hint: ptr.shard_hint.map(|h| hex_encode(&h)),
        }),
        on_disk_size: Some(file.disk_size),
        size_matches_pointer: file.committed_size.map(|size| size == file.disk_size),
    })
}

/// Render the `WhyResult` as human-readable text output.
fn render_text(result: &WhyResult, mode: OutputMode) {
    let style = CliStyle::resolve(mode);

    println!("File: {}", result.path);
    println!();

    // Tracking status.
    if result.tracked {
        let rule = result.tracking_rule.as_deref().unwrap_or("filter=crab");
        println!("  {}", style.ok(&format!("Tracked by crab ({rule})")));
    } else {
        println!(
            "  {} Not tracked by crab",
            if style.is_enabled() { "○" } else { "-" }
        );
        println!();
        println!("  This file is not matched by any filter=crab rule in .gitattributes.");
        return;
    }

    // Hydration state.
    if let Some(state) = &result.hydration_state {
        let state_display = match state.as_str() {
            "pointer" => style.warn("Pointer (dehydrated)"),
            "hydrated" => style.ok("Hydrated"),
            "modified" => style.warn("Modified (size differs from committed pointer)"),
            other => format!("  {other}"),
        };
        println!("  State: {state_display}");
    }

    // Pointer metadata.
    if let Some(ref info) = result.pointer_metadata {
        println!();
        println!("  Pointer metadata:");
        println!("    file-hash:     {}", info.file_hash);
        println!("    original-size: {} bytes", info.original_size);
        if let Some(ref hint) = info.shard_hint {
            println!("    shard-hint:    {hint}");
        }
    }

    // On-disk size.
    if let Some(size) = result.on_disk_size {
        println!("  On-disk size: {size} bytes");
    }

    // Size match.
    if let Some(matches) = result.size_matches_pointer {
        if matches {
            println!("  {}", style.ok("Size matches committed pointer"));
        } else {
            println!("  {}", style.warn("Size does NOT match committed pointer"));
        }
    }
}

#[cfg(test)]
#[path = "why_tests.rs"]
mod tests;
