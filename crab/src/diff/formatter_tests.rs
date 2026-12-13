use super::*;
use crab_diff::types::{ChunkDiffReport, ChunkSequenceSourceKind, SegmentDiff};

fn make_modified_report(path: &str) -> FileDiffEntry {
    FileDiffEntry {
        report: ChunkDiffReport {
            path: path.to_string(),
            status: FileStatus::Modified,
            old_size: 10_737_418_240,
            new_size: 10_737_418_240,
            unchanged_segments: 157,
            unchanged_bytes: 10_690_232_320,
            removed_segments: 3,
            removed_bytes: 47_185_920,
            added_segments: 3,
            added_bytes: 47_185_920,
            delta_bytes: 47_185_920,
            dedup_ratio: 0.9956,
            changed_byte_ranges: vec![(4_521_984_000, 47_185_920)],
            segment_details: vec![],
            annotations: vec!["tensor layers.23.attention.weight: 12.0 MB modified".to_string()],
            chunk_metrics: None,
        },
    }
}

fn make_chunk_metric_report(path: &str) -> FileDiffEntry {
    let mut entry = make_modified_report(path);
    entry.report.old_size = 100;
    entry.report.new_size = 120;
    entry.report.unchanged_segments = 2;
    entry.report.removed_segments = 1;
    entry.report.added_segments = 2;
    entry.report.unchanged_bytes = 80;
    entry.report.removed_bytes = 20;
    entry.report.added_bytes = 40;
    entry.report.delta_bytes = 40;
    entry.report.dedup_ratio = 80.0 / 120.0;
    entry.report.chunk_metrics = Some(ChunkDiffMetrics {
        old_source: ChunkSequenceSourceKind::Committed,
        new_source: ChunkSequenceSourceKind::Staged,
        old_chunks: 3,
        new_chunks: 4,
        unchanged_chunks: 2,
        removed_chunks: 1,
        added_chunks: 2,
        old_bytes: 100,
        new_bytes: 120,
        unchanged_bytes: 80,
        removed_bytes: 20,
        added_bytes: 40,
        signed_delta_bytes: 20,
        reuse_ratio: 80.0 / 120.0,
        changed_byte_ranges_old: vec![(80, 20)],
        changed_byte_ranges_new: vec![(80, 40)],
    });
    entry
}

fn make_added_report(path: &str) -> FileDiffEntry {
    FileDiffEntry {
        report: ChunkDiffReport {
            path: path.to_string(),
            status: FileStatus::Added,
            old_size: 0,
            new_size: 1228,
            unchanged_segments: 0,
            unchanged_bytes: 0,
            removed_segments: 0,
            removed_bytes: 0,
            added_segments: 1,
            added_bytes: 1228,
            delta_bytes: 1228,
            dedup_ratio: 0.0,
            changed_byte_ranges: vec![],
            segment_details: vec![],
            annotations: vec![],
            chunk_metrics: None,
        },
    }
}

fn make_deleted_report(path: &str) -> FileDiffEntry {
    FileDiffEntry {
        report: ChunkDiffReport {
            path: path.to_string(),
            status: FileStatus::Deleted,
            old_size: 2048,
            new_size: 0,
            unchanged_segments: 0,
            unchanged_bytes: 0,
            removed_segments: 2,
            removed_bytes: 2048,
            added_segments: 0,
            added_bytes: 0,
            delta_bytes: 0,
            dedup_ratio: 0.0,
            changed_byte_ranges: vec![],
            segment_details: vec![],
            annotations: vec![],
            chunk_metrics: None,
        },
    }
}

fn make_summary() -> DiffSummary {
    DiffSummary {
        files_changed: 3,
        total_segments_changed: 6,
        total_delta_bytes: 47_187_148,
    }
}

#[test]
fn format_size_bytes() {
    assert_eq!(format_size(0), "0 B");
    assert_eq!(format_size(512), "512 B");
    assert_eq!(format_size(1023), "1023 B");
}

#[test]
fn format_size_kilobytes() {
    assert_eq!(format_size(1024), "1.0 KB");
    assert_eq!(format_size(1536), "1.5 KB");
}

#[test]
fn format_size_megabytes() {
    assert_eq!(format_size(1_048_576), "1.0 MB");
    assert_eq!(format_size(47_185_920), "45.0 MB");
}

#[test]
fn format_size_gigabytes() {
    assert_eq!(format_size(1_073_741_824), "1.0 GB");
    assert_eq!(format_size(10_737_418_240), "10.0 GB");
}

#[test]
fn format_size_terabytes() {
    assert_eq!(format_size(1_099_511_627_776), "1.0 TB");
}

#[test]
fn name_only_output() {
    let reports = vec![
        make_added_report("z_file.txt"),
        make_modified_report("a_model.safetensors"),
    ];
    let summary = make_summary();
    let mut buf = Vec::new();
    format_diff(
        &reports,
        &summary,
        OutputMode::NameOnly,
        false,
        false,
        &mut buf,
    )
    .unwrap();
    let output = String::from_utf8(buf).unwrap();
    let lines: Vec<&str> = output.lines().collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0], "a_model.safetensors");
    assert_eq!(lines[1], "z_file.txt");
}

#[test]
fn stat_output_contains_summary() {
    let summary = make_summary();
    let mut buf = Vec::new();
    format_diff(&[], &summary, OutputMode::Stat, false, false, &mut buf).unwrap();
    let output = String::from_utf8(buf).unwrap();
    assert!(output.contains("3 files changed"));
    assert!(output.contains("6 chunks changed"));
    assert!(output.contains("45.0 MB delta"));
}

#[test]
fn stat_output_contains_large_file_reuse_metrics() {
    let reports = vec![make_chunk_metric_report("model.bin")];
    let summary = make_summary();
    let mut buf = Vec::new();
    format_diff(&reports, &summary, OutputMode::Stat, false, false, &mut buf).unwrap();
    let output = String::from_utf8(buf).unwrap();

    assert!(output.contains("model.bin: 100 B -> 120 B"));
    assert!(output.contains("3 chunks changed"));
    assert!(output.contains("+20 B"));
    assert!(output.contains("66.7% reuse"));
    assert!(output.contains("3 files changed"));
}

#[test]
fn human_output_modified_file() {
    let reports = vec![make_modified_report("model.safetensors")];
    let summary = make_summary();
    let mut buf = Vec::new();
    format_diff(
        &reports,
        &summary,
        OutputMode::Human,
        false,
        false,
        &mut buf,
    )
    .unwrap();
    let output = String::from_utf8(buf).unwrap();
    assert!(output.contains("model.safetensors:"));
    assert!(output.contains("10.0 GB"));
    assert!(output.contains("6 chunks changed"));
    assert!(output.contains("45.0 MB delta"));
    assert!(output.contains("99.6% dedup"));
    assert!(output.contains("  tensor layers.23.attention.weight: 12.0 MB modified"));
}

#[test]
fn human_output_added_file() {
    let reports = vec![make_added_report("config.json")];
    let summary = make_summary();
    let mut buf = Vec::new();
    format_diff(
        &reports,
        &summary,
        OutputMode::Human,
        false,
        false,
        &mut buf,
    )
    .unwrap();
    let output = String::from_utf8(buf).unwrap();
    assert!(output.contains("config.json: added (1.2 KB, 1 chunks)"));
}

#[test]
fn human_output_deleted_file() {
    let reports = vec![make_deleted_report("old.bin")];
    let summary = make_summary();
    let mut buf = Vec::new();
    format_diff(
        &reports,
        &summary,
        OutputMode::Human,
        false,
        false,
        &mut buf,
    )
    .unwrap();
    let output = String::from_utf8(buf).unwrap();
    assert!(output.contains("old.bin: deleted (2.0 KB, 2 chunks)"));
}

#[test]
fn human_output_sorted_by_path() {
    let reports = vec![
        make_added_report("z_last.txt"),
        make_deleted_report("a_first.bin"),
        make_modified_report("m_middle.safetensors"),
    ];
    let summary = make_summary();
    let mut buf = Vec::new();
    format_diff(
        &reports,
        &summary,
        OutputMode::Human,
        false,
        false,
        &mut buf,
    )
    .unwrap();
    let output = String::from_utf8(buf).unwrap();
    let lines: Vec<&str> = output.lines().collect();
    // First file line should be a_first, then m_middle, then z_last.
    let file_lines: Vec<&&str> = lines
        .iter()
        .filter(|l| !l.starts_with("  ") && !l.is_empty() && !l.contains("files changed"))
        .collect();
    assert!(file_lines[0].starts_with("a_first.bin"));
    assert!(file_lines[1].starts_with("m_middle.safetensors"));
    assert!(file_lines[2].starts_with("z_last.txt"));
}

#[test]
fn byte_ranges_shown_when_enabled() {
    let reports = vec![make_modified_report("model.safetensors")];
    let summary = make_summary();
    let mut buf = Vec::new();
    format_diff(&reports, &summary, OutputMode::Human, false, true, &mut buf).unwrap();
    let output = String::from_utf8(buf).unwrap();
    assert!(output.contains("bytes 4521984000\u{2013}4569169920 changed"));
}

#[test]
fn verbose_shows_segment_details() {
    let mut entry = make_modified_report("model.safetensors");
    entry.report.segment_details = vec![
        SegmentDiff {
            index: 42,
            status: SegmentStatus::Removed,
            old_xorb_hash: Some("a1b2c3d4e5f6".to_string()),
            new_xorb_hash: None,
            old_chunk_range: Some((0, 3)),
            new_chunk_range: None,
            bytes: 15_728_640,
        },
        SegmentDiff {
            index: 42,
            status: SegmentStatus::Added,
            old_xorb_hash: None,
            new_xorb_hash: Some("d4e5f6a1b2c3".to_string()),
            old_chunk_range: None,
            new_chunk_range: Some((0, 3)),
            bytes: 15_728_640,
        },
    ];
    let summary = make_summary();
    let mut buf = Vec::new();
    format_diff(
        &[entry],
        &summary,
        OutputMode::HumanVerbose,
        false,
        false,
        &mut buf,
    )
    .unwrap();
    let output = String::from_utf8(buf).unwrap();
    assert!(output.contains("segment[42]: xorb a1b2c3.. [0..3] (15.0 MB) removed"));
    assert!(output.contains("segment[42]: xorb d4e5f6.. [0..3] (15.0 MB) added"));
}

#[test]
fn json_output_round_trips() {
    let reports = vec![
        make_modified_report("model.safetensors"),
        make_added_report("config.json"),
    ];
    let summary = make_summary();
    let mut buf = Vec::new();
    format_diff(&reports, &summary, OutputMode::Json, false, false, &mut buf).unwrap();

    let value: serde_json::Value = serde_json::from_slice(&buf).unwrap();
    assert!(value.get("files").unwrap().is_array());
    assert!(value.get("summary").unwrap().is_object());
    let files = value["files"].as_array().unwrap();
    assert_eq!(files.len(), 2);
    // Sorted by path.
    assert_eq!(files[0]["report"]["path"], "config.json");
    assert_eq!(files[1]["report"]["path"], "model.safetensors");
}

#[test]
fn color_output_contains_ansi_codes() {
    let reports = vec![make_added_report("new.txt")];
    let summary = make_summary();
    let mut buf = Vec::new();
    format_diff(&reports, &summary, OutputMode::Human, true, false, &mut buf).unwrap();
    let output = String::from_utf8(buf).unwrap();
    assert!(output.contains(GREEN));
    assert!(output.contains(RESET));
}

#[test]
fn git_native_file_output() {
    let entry = FileDiffEntry {
        report: ChunkDiffReport {
            path: "readme.md".to_string(),
            status: FileStatus::GitNative,
            old_size: 100,
            new_size: 200,
            unchanged_segments: 0,
            unchanged_bytes: 0,
            removed_segments: 0,
            removed_bytes: 0,
            added_segments: 0,
            added_bytes: 0,
            delta_bytes: 0,
            dedup_ratio: 0.0,
            changed_byte_ranges: vec![],
            segment_details: vec![],
            annotations: vec![],
            chunk_metrics: None,
        },
    };
    let summary = DiffSummary {
        files_changed: 1,
        total_segments_changed: 0,
        total_delta_bytes: 0,
    };
    let mut buf = Vec::new();
    format_diff(
        &[entry],
        &summary,
        OutputMode::Human,
        false,
        false,
        &mut buf,
    )
    .unwrap();
    let output = String::from_utf8(buf).unwrap();
    assert!(output.contains("readme.md: git-native (chunk diff unavailable)"));
}
