use super::*;

// --- format_uptime tests ---

#[test]
fn uptime_less_than_one_minute() {
    assert_eq!(format_uptime(0), "< 1m");
    assert_eq!(format_uptime(30), "< 1m");
    assert_eq!(format_uptime(59), "< 1m");
}

#[test]
fn uptime_exact_minutes() {
    assert_eq!(format_uptime(60), "1m");
    assert_eq!(format_uptime(300), "5m");
    assert_eq!(format_uptime(3540), "59m");
}

#[test]
fn uptime_hours_and_minutes() {
    assert_eq!(format_uptime(3600), "1h");
    assert_eq!(format_uptime(3600 + 15 * 60), "1h 15m");
    assert_eq!(format_uptime(2 * 3600 + 30 * 60), "2h 30m");
    assert_eq!(format_uptime(23 * 3600 + 59 * 60), "23h 59m");
}

#[test]
fn uptime_days_and_hours() {
    assert_eq!(format_uptime(86400), "1d");
    assert_eq!(format_uptime(86400 + 3600), "1d 1h");
    assert_eq!(format_uptime(3 * 86400 + 5 * 3600), "3d 5h");
    assert_eq!(format_uptime(30 * 86400), "30d");
}

// --- redact_source tests ---

#[test]
fn redact_short_source_unchanged() {
    assert_eq!(redact_source("crab://b/repo"), "crab://b/repo");
    assert_eq!(redact_source("s3://bucket/data"), "s3://bucket/data");
}

#[test]
fn redact_exactly_20_chars_unchanged() {
    let source = "12345678901234567890"; // exactly 20
    assert_eq!(redact_source(source), source);
}

#[test]
fn redact_long_source_truncated() {
    let source = "crab://my-bucket/org/ml-models/v2";
    let redacted = redact_source(source);
    assert_eq!(redacted, "crab://my-bucket/org\u{2026}");
    assert_eq!(redacted.chars().count(), 21); // 20 chars + ellipsis
}

#[test]
fn redact_local_path_long() {
    let source = "/home/user/projects/my-very-long-repo-name";
    let redacted = redact_source(source);
    assert_eq!(redacted, "/home/user/projects/\u{2026}");
}

#[test]
fn mount_list_payload_redacts_tcp_control_token() {
    let entry = crate::vfs::mounts_registry::MountEntry {
        mountpoint: "/mnt/models".to_owned(),
        source: "crab://bucket/ml-models".to_owned(),
        git_ref: "refs/heads/main".to_owned(),
        pid: 4_000_000_000,
        start_time: "2024-01-15T10:30:00Z".to_owned(),
        read_only: false,
        name: "ml-models".to_owned(),
        backend: Some("nfs".to_owned()),
        log_path: Some("/tmp/crab-nfs.log".to_owned()),
        control_endpoint: Some("tcp:127.0.0.1:50000?token=secret-token".to_owned()),
    };

    let payload = MountListEntry::from(entry);

    assert_eq!(
        payload.control_endpoint.as_deref(),
        Some("tcp:127.0.0.1:50000?token=<redacted>")
    );
}

// --- short_ref tests ---

#[test]
fn short_ref_strips_refs_heads_prefix() {
    assert_eq!(short_ref("refs/heads/main"), "main");
    assert_eq!(short_ref("refs/heads/feature-x"), "feature-x");
}

#[test]
fn short_ref_preserves_other_refs() {
    assert_eq!(short_ref("refs/tags/v1.0"), "refs/tags/v1.0");
    assert_eq!(short_ref("main"), "main");
}

// --- parse_iso8601_to_unix tests ---

#[test]
fn parse_epoch() {
    assert_eq!(parse_iso8601_to_unix("1970-01-01T00:00:00Z"), Some(0));
}

#[test]
fn parse_known_timestamp() {
    // 2024-01-15T10:30:00Z = 1705314600
    assert_eq!(
        parse_iso8601_to_unix("2024-01-15T10:30:00Z"),
        Some(1_705_314_600)
    );
}

#[test]
fn parse_invalid_format_returns_none() {
    assert_eq!(parse_iso8601_to_unix("not-a-timestamp"), None);
    assert_eq!(parse_iso8601_to_unix("2024-01-15 10:30:00"), None);
    assert_eq!(parse_iso8601_to_unix(""), None);
}

// --- days_from_civil tests ---

#[test]
fn days_from_civil_epoch() {
    assert_eq!(days_from_civil(1970, 1, 1), Some(0));
}

#[test]
fn days_from_civil_known_date() {
    // 2024-01-15 is day 19737 since epoch
    assert_eq!(days_from_civil(2024, 1, 15), Some(19_737));
}

#[test]
fn days_from_civil_invalid_month() {
    assert_eq!(days_from_civil(2024, 0, 1), None);
    assert_eq!(days_from_civil(2024, 13, 1), None);
}

// --- truncate_col tests ---

#[test]
fn truncate_col_short_string() {
    assert_eq!(truncate_col("hello", 10), "hello");
}

#[test]
fn truncate_col_exact_fit() {
    assert_eq!(truncate_col("hello", 5), "hello");
}

#[test]
fn truncate_col_too_long() {
    let result = truncate_col("hello world", 8);
    assert_eq!(result, "hello w\u{2026}");
}

// --- Integration-style test for run_mount_list ---

#[test]
fn run_mount_list_empty_registry() {
    // Set HOME to a temp dir so registry_path() resolves to an empty file.
    let tmp = tempfile::tempdir().unwrap();
    let _home = set_test_home(tmp.path());
    let result = run_mount_list(false);
    assert!(result.is_ok());
}

#[test]
fn run_mount_list_json_empty_registry() {
    let tmp = tempfile::tempdir().unwrap();
    let _home = set_test_home(tmp.path());
    let result = run_mount_list(true);
    assert!(result.is_ok());
}

#[test]
fn run_mount_list_with_entries() {
    use crate::vfs::mounts_registry;

    let tmp = tempfile::tempdir().unwrap();
    let _home = set_test_home(tmp.path());

    // Create the mounts directory and add entries.
    let mounts_dir = tmp.path().join(".crab").join("mounts");
    std::fs::create_dir_all(&mounts_dir).unwrap();
    let registry_path = mounts_dir.join("mounts.json");

    let entry = mounts_registry::MountEntry {
        mountpoint: "/mnt/models".to_owned(),
        source: "crab://bucket/ml-models".to_owned(),
        git_ref: "refs/heads/main".to_owned(),
        pid: 4_000_000_000, // non-existent PID -> stale
        start_time: "2024-01-15T10:30:00Z".to_owned(),
        read_only: false,
        name: "ml-models".to_owned(),
        backend: None,
        log_path: None,
        control_endpoint: None,
    };
    mounts_registry::add_entry(&registry_path, entry).unwrap();

    // Table output should work.
    let result = run_mount_list(false);
    assert!(result.is_ok());

    // JSON output should work.
    let result = run_mount_list(true);
    assert!(result.is_ok());
}
