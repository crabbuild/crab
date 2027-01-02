//! `crab ls-files` — list files tracked by crab.
//!
//! Walks the working tree and reports files matching `.gitattributes`
//! patterns with `filter=crab`, showing their hydration state and
//! pointer metadata.

use std::path::Path;

use serde::Serialize;

use super::tracked;
use crate::core::error::Result;
use crate::core::output::{OutputMode, emit_json};
use crab_types::pointer::hex_encode;

/// Output mode for `ls-files`.
pub struct LsFilesArgs {
    /// Show full 64-char hashes instead of abbreviated 10-char.
    pub long: bool,
    /// Show file sizes in human-readable format.
    pub size: bool,
    /// Show only file names, no OID or marker.
    pub name_only: bool,
    /// Output mode resolved from CLI flags.
    pub mode: OutputMode,
    /// Show debug info (all fields).
    pub debug: bool,
}

/// Run `crab ls-files` in the current working directory.
pub fn run_ls_files(args: &LsFilesArgs) -> Result<()> {
    let cwd = std::env::current_dir()?;
    run_ls_files_in(&cwd, args)
}

/// List crab-tracked files rooted at `root`.
pub fn run_ls_files_in(root: &Path, args: &LsFilesArgs) -> Result<()> {
    let mut entries = Vec::new();
    let table = !args.name_only && !args.debug && args.mode != OutputMode::Json;
    tracked::walk(root, table, |path, file| {
        let state = if file.pointer.is_some() {
            "pointer"
        } else if file.modified() {
            "modified"
        } else if file.committed_size.is_some() {
            "hydrated"
        } else {
            "local"
        };
        entries.push(FileEntry {
            path: path.to_string_lossy().into_owned(),
            state,
            size: file.disk_size,
            hash: file.pointer.map(|ptr| hex_encode(&ptr.file_hash)),
        });
    })?;
    entries.sort_by(|a, b| a.path.cmp(&b.path));

    if args.mode == OutputMode::Json {
        let payload = LsFilesPayload {
            files: entries.into_iter().map(LsFileEntry::from).collect(),
        };
        emit_json("ls-files", "1.1", payload)?;
    } else {
        if table && !entries.is_empty() {
            print_header(args);
        }
        for entry in &entries {
            print_entry(entry, args);
        }
        if table && !entries.is_empty() {
            print_legend();
        }
    }

    Ok(())
}

/// A single tracked file entry.
struct FileEntry {
    /// Relative path from the repo root.
    path: String,
    /// Whether the file is hydrated (full content) or a pointer.
    state: &'static str,
    /// File size on disk.
    size: u64,
    /// Abbreviated hash from the pointer, if available.
    hash: Option<String>,
}

fn print_header(args: &LsFilesArgs) {
    let hash_width = if args.long { 64 } else { 10 };
    if args.size {
        println!(
            "{:<hash_width$}  {:<10}  {:>9}  File",
            "Hash", "State", "On disk"
        );
    } else {
        println!("{:<hash_width$}  {:<10}  File", "Hash", "State");
    }
}

fn print_legend() {
    println!("\nPointer files need `crab hydrate <path>` to download their contents.");
    println!("Modified = size differs from HEAD. Local = no pointer found in HEAD.");
}

fn print_entry(entry: &FileEntry, args: &LsFilesArgs) {
    if args.debug {
        println!(
            "filepath: {}\n    size: {}\n hydrated: {}\n     oid: {}\n",
            tracked::display_path(&entry.path),
            entry.size,
            entry.state != "pointer",
            entry.hash.as_deref().unwrap_or("<none>"),
        );
        return;
    }

    if args.name_only {
        println!("{}", entry.path);
        return;
    }

    let status = entry.state;
    let hash_width = if args.long { 64 } else { 10 };
    let oid_display = match &entry.hash {
        Some(h) => {
            let len = if args.long {
                h.len().min(64)
            } else {
                10.min(h.len())
            };
            &h[..len]
        }
        None => "—",
    };

    if args.size {
        println!(
            "{:<hash_width$}  {:<10}  {:>9}  {}",
            oid_display,
            status,
            format_bytes(entry.size),
            tracked::display_path(&entry.path),
            hash_width = hash_width,
        );
    } else {
        println!(
            "{:<hash_width$}  {:<10}  {}",
            oid_display,
            status,
            tracked::display_path(&entry.path),
            hash_width = hash_width,
        );
    }
}

/// Serializable payload for `--json` output. Field names match the
/// pre-envelope bare JSON that `ls-files` used to emit.
#[derive(Serialize, schemars::JsonSchema)]
pub struct LsFilesPayload {
    files: Vec<LsFileEntry>,
}

/// A single file entry in the JSON payload.
#[derive(Serialize, schemars::JsonSchema)]
pub struct LsFileEntry {
    name: String,
    size: u64,
    hydrated: bool,
    oid: Option<String>,
}

impl From<FileEntry> for LsFileEntry {
    fn from(e: FileEntry) -> Self {
        Self {
            name: e.path,
            size: e.size,
            hydrated: e.state != "pointer",
            oid: e.hash,
        }
    }
}

fn format_bytes(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * KB;
    const GB: u64 = 1024 * MB;

    if bytes >= GB {
        format!("{:.1} GB", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{:.1} MB", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{:.1} KB", bytes as f64 / KB as f64)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
#[path = "ls_files_tests.rs"]
mod tests;
