//! Output rendering: human / JSON / stat / name-only formatting.

use std::io::Write;

use crab_diff::types::{
    ChunkDiffMetrics, DiffSummary, FileDiffEntry, FileStatus, OutputMode, SegmentStatus,
};

// ANSI color codes — applied conditionally, no external dependency needed.
const GREEN: &str = "\x1b[32m";
const RED: &str = "\x1b[31m";
const YELLOW: &str = "\x1b[33m";
const DIM: &str = "\x1b[2m";
const RESET: &str = "\x1b[0m";

/// Format a byte count into a human-friendly size string.
///
/// Uses B (no decimal) for values < 1024, then KB/MB/GB/TB with one
/// decimal place.
pub fn format_size(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * KB;
    const GB: u64 = 1024 * MB;
    const TB: u64 = 1024 * GB;

    match bytes {
        0..KB => format!("{bytes} B"),
        KB..MB => format!("{:.1} KB", bytes as f64 / KB as f64),
        MB..GB => format!("{:.1} MB", bytes as f64 / MB as f64),
        GB..TB => format!("{:.1} GB", bytes as f64 / GB as f64),
        _ => format!("{:.1} TB", bytes as f64 / TB as f64),
    }
}

/// Render diff results to the given writer.
///
/// Reports are sorted by file path before rendering regardless of mode.
/// The `show_byte_ranges` flag controls whether changed byte offset
/// ranges are printed under each file in human-readable modes.
pub fn format_diff(
    reports: &[FileDiffEntry],
    summary: &DiffSummary,
    mode: OutputMode,
    color: bool,
    show_byte_ranges: bool,
    writer: &mut dyn Write,
) -> std::io::Result<()> {
    let mut sorted: Vec<&FileDiffEntry> = reports.iter().collect();
    sorted.sort_by(|a, b| a.report.path.cmp(&b.report.path));

    match mode {
        OutputMode::Json => format_json(&sorted, summary, writer),
        OutputMode::NameOnly => format_name_only(&sorted, writer),
        OutputMode::Stat => format_stat(&sorted, summary, color, writer),
        OutputMode::Human => format_human(&sorted, summary, color, show_byte_ranges, false, writer),
        OutputMode::HumanVerbose => {
            format_human(&sorted, summary, color, show_byte_ranges, true, writer)
        }
    }
}

/// JSON output: `{ "files": [...], "summary": {...} }`.
fn format_json(
    sorted: &[&FileDiffEntry],
    summary: &DiffSummary,
    writer: &mut dyn Write,
) -> std::io::Result<()> {
    #[derive(serde::Serialize)]
    struct JsonOutput<'a> {
        files: Vec<&'a FileDiffEntry>,
        summary: &'a DiffSummary,
    }
    let output = JsonOutput {
        files: sorted.to_vec(),
        summary,
    };
    serde_json::to_writer_pretty(writer, &output).map_err(std::io::Error::other)?;
    Ok(())
}

/// Name-only: one path per line.
fn format_name_only(sorted: &[&FileDiffEntry], writer: &mut dyn Write) -> std::io::Result<()> {
    for entry in sorted {
        writeln!(writer, "{}", entry.report.path)?;
    }
    Ok(())
}

/// Summary line: `<N> files changed, <M> chunks changed, <delta> delta`.
fn format_summary(
    summary: &DiffSummary,
    display_delta_bytes: u64,
    color: bool,
    writer: &mut dyn Write,
) -> std::io::Result<()> {
    let delta = format_size(display_delta_bytes);
    if color {
        writeln!(
            writer,
            "{YELLOW}{} files changed{RESET}, {} chunks changed, {} delta",
            summary.files_changed, summary.total_segments_changed, delta,
        )
    } else {
        writeln!(
            writer,
            "{} files changed, {} chunks changed, {} delta",
            summary.files_changed, summary.total_segments_changed, delta,
        )
    }
}

/// Stat output: one compact line per file plus the aggregate summary.
fn format_stat(
    sorted: &[&FileDiffEntry],
    summary: &DiffSummary,
    color: bool,
    writer: &mut dyn Write,
) -> std::io::Result<()> {
    for entry in sorted {
        let r = &entry.report;
        if let Some(metrics) = &r.chunk_metrics {
            format_large_file_stat(r.path.as_str(), r.status, metrics, color, writer)?;
            continue;
        }

        let changed = r.added_segments + r.removed_segments;
        let delta = format_size(r.delta_bytes);
        if color {
            writeln!(
                writer,
                "{YELLOW}{}: {changed} chunks changed ({delta} delta, {:.1}% dedup){RESET}",
                r.path,
                r.dedup_ratio * 100.0
            )?;
        } else {
            writeln!(
                writer,
                "{}: {changed} chunks changed ({delta} delta, {:.1}% dedup)",
                r.path,
                r.dedup_ratio * 100.0
            )?;
        }
    }

    if !sorted.is_empty() {
        writeln!(writer)?;
    }
    format_summary(
        summary,
        display_total_delta_bytes(sorted, summary),
        color,
        writer,
    )
}

fn format_large_file_stat(
    path: &str,
    status: FileStatus,
    metrics: &ChunkDiffMetrics,
    color: bool,
    writer: &mut dyn Write,
) -> std::io::Result<()> {
    let changed = metrics.added_chunks + metrics.removed_chunks;
    let delta = format_signed_size(metrics.signed_delta_bytes);
    let reuse = metrics.reuse_ratio * 100.0;
    let line = match status {
        FileStatus::Added => format!(
            "{path}: added {}, {changed} chunks changed ({delta} size delta, {reuse:.1}% reuse)",
            format_size(metrics.new_bytes)
        ),
        FileStatus::Deleted => format!(
            "{path}: deleted {}, {changed} chunks changed ({delta} size delta, {reuse:.1}% reuse)",
            format_size(metrics.old_bytes)
        ),
        FileStatus::Modified => format!(
            "{path}: {} -> {}, {changed} chunks changed ({delta} size delta, {reuse:.1}% reuse)",
            format_size(metrics.old_bytes),
            format_size(metrics.new_bytes)
        ),
        FileStatus::GitNative => format!("{path}: git-native (chunk diff unavailable)"),
    };

    if color {
        writeln!(writer, "{YELLOW}{line}{RESET}")
    } else {
        writeln!(writer, "{line}")
    }
}

fn format_signed_size(delta: i64) -> String {
    match delta.cmp(&0) {
        std::cmp::Ordering::Greater => format!("+{}", format_size(delta as u64)),
        std::cmp::Ordering::Less => format!("-{}", format_size(delta.unsigned_abs())),
        std::cmp::Ordering::Equal => "0 B".to_owned(),
    }
}

/// Human-readable output with optional verbose segment details.
fn format_human(
    sorted: &[&FileDiffEntry],
    summary: &DiffSummary,
    color: bool,
    show_byte_ranges: bool,
    verbose: bool,
    writer: &mut dyn Write,
) -> std::io::Result<()> {
    for entry in sorted {
        let r = &entry.report;
        match r.status {
            FileStatus::Added => {
                let size = format_size(r.new_size);
                let chunks = r
                    .chunk_metrics
                    .as_ref()
                    .map_or(r.added_segments, |metrics| metrics.new_chunks);
                if color {
                    writeln!(
                        writer,
                        "{GREEN}{}: added ({size}, {chunks} chunks){RESET}",
                        r.path
                    )?;
                } else {
                    writeln!(writer, "{}: added ({size}, {chunks} chunks)", r.path)?;
                }
            }
            FileStatus::Deleted => {
                let size = format_size(r.old_size);
                let chunks = r
                    .chunk_metrics
                    .as_ref()
                    .map_or(r.removed_segments, |metrics| metrics.old_chunks);
                if color {
                    writeln!(
                        writer,
                        "{RED}{}: deleted ({size}, {chunks} chunks){RESET}",
                        r.path
                    )?;
                } else {
                    writeln!(writer, "{}: deleted ({size}, {chunks} chunks)", r.path)?;
                }
            }
            FileStatus::Modified => {
                let old = format_size(r.old_size);
                let new = format_size(r.new_size);
                let changed = r
                    .chunk_metrics
                    .as_ref()
                    .map_or(r.added_segments + r.removed_segments, |metrics| {
                        metrics.added_chunks + metrics.removed_chunks
                    });
                let (delta, ratio_label) = if let Some(metrics) = &r.chunk_metrics {
                    (
                        format!(
                            "{} size delta",
                            format_signed_size(metrics.signed_delta_bytes)
                        ),
                        "reuse",
                    )
                } else {
                    (format!("{} delta", format_size(r.delta_bytes)), "dedup")
                };
                let ratio = format!("{:.1}", r.dedup_ratio * 100.0);
                if color {
                    writeln!(
                        writer,
                        "{YELLOW}{}: {old} → {new}, {changed} chunks changed ({delta}, {ratio}% {ratio_label}){RESET}",
                        r.path,
                    )?;
                } else {
                    writeln!(
                        writer,
                        "{}: {old} → {new}, {changed} chunks changed ({delta}, {ratio}% {ratio_label})",
                        r.path,
                    )?;
                }
            }
            FileStatus::GitNative => {
                if color {
                    writeln!(
                        writer,
                        "{DIM}{}: git-native (chunk diff unavailable){RESET}",
                        r.path
                    )?;
                } else {
                    writeln!(writer, "{}: git-native (chunk diff unavailable)", r.path)?;
                }
            }
        }

        // Verbose segment details (only for Human/HumanVerbose, not GitNative).
        if verbose && r.status != FileStatus::GitNative {
            for seg in &r.segment_details {
                let hash_str = match seg.status {
                    SegmentStatus::Added => seg
                        .new_xorb_hash
                        .as_deref()
                        .map(truncate_hash)
                        .unwrap_or_default(),
                    SegmentStatus::Removed | SegmentStatus::Unchanged => seg
                        .old_xorb_hash
                        .as_deref()
                        .map(truncate_hash)
                        .unwrap_or_default(),
                };
                let range = match seg.status {
                    SegmentStatus::Added => seg.new_chunk_range,
                    SegmentStatus::Removed | SegmentStatus::Unchanged => seg.old_chunk_range,
                };
                let range_str = range
                    .map(|(s, e)| format!("[{s}..{e}]"))
                    .unwrap_or_default();
                let size = format_size(seg.bytes);
                let status_str = match seg.status {
                    SegmentStatus::Unchanged => "unchanged",
                    SegmentStatus::Added => "added",
                    SegmentStatus::Removed => "removed",
                };
                let line = format!(
                    "  segment[{}]: xorb {hash_str} {range_str} ({size}) {status_str}",
                    seg.index,
                );
                if color {
                    match seg.status {
                        SegmentStatus::Added => writeln!(writer, "{GREEN}{line}{RESET}")?,
                        SegmentStatus::Removed => writeln!(writer, "{RED}{line}{RESET}")?,
                        SegmentStatus::Unchanged => writeln!(writer, "{DIM}{line}{RESET}")?,
                    }
                } else {
                    writeln!(writer, "{line}")?;
                }
            }
        }

        // Byte ranges.
        if show_byte_ranges && r.status != FileStatus::GitNative {
            for &(offset, length) in &r.changed_byte_ranges {
                let end = offset + length;
                writeln!(writer, "  bytes {offset}\u{2013}{end} changed")?;
            }
        }

        // Annotations (indented under the file line).
        for ann in &r.annotations {
            writeln!(writer, "  {ann}")?;
        }
    }

    // Blank line before summary when there are file entries.
    if !sorted.is_empty() {
        writeln!(writer)?;
    }
    format_summary(
        summary,
        display_total_delta_bytes(sorted, summary),
        color,
        writer,
    )
}

fn display_total_delta_bytes(sorted: &[&FileDiffEntry], summary: &DiffSummary) -> u64 {
    if sorted.is_empty() {
        return summary.total_delta_bytes;
    }

    sorted
        .iter()
        .filter(|entry| entry.report.status != FileStatus::GitNative)
        .map(|entry| {
            entry
                .report
                .chunk_metrics
                .as_ref()
                .map_or(entry.report.delta_bytes, |metrics| {
                    metrics.signed_delta_bytes.unsigned_abs()
                })
        })
        .sum()
}

/// Truncate a hex hash to 6 chars followed by `..`.
fn truncate_hash(hash: &str) -> String {
    if hash.len() > 6 {
        format!("{}..", &hash[..6])
    } else {
        format!("{hash}..")
    }
}

#[cfg(test)]
#[path = "formatter_tests.rs"]
mod tests;
