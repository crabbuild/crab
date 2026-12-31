use super::*;

/// 1 h wall-clock window. Matches the CLI default in I1a.
const ONE_HOUR: Duration = Duration::from_secs(3_600);

// 2025-01-01T00:00:00Z
const T_2025_01_01: i64 = 1_735_689_600;
/// Ceiling high enough that no test trips it unless it's
/// explicitly testing the ceiling path.
const NO_CEILING: u32 = 1_000_000;

// ── Window alignment ───────────────────────────────────────

#[test]
fn one_hour_window_splits_three_hours_into_three_windows() {
    // Entries at 00:15, 01:30, 02:45 within the same day →
    // three 1 h windows with aligned boundaries.
    let entries = vec![
        staged_entry("a", "", 10, T_2025_01_01 + 15 * 60),
        staged_entry("b", "", 20, T_2025_01_01 + 3_600 + 30 * 60),
        staged_entry("c", "", 30, T_2025_01_01 + 2 * 3_600 + 45 * 60),
    ];

    let windows = plan_commit_windows(entries, ONE_HOUR, NO_CEILING).unwrap();
    assert_eq!(windows.len(), 3);

    assert_eq!(windows[0].window_start, T_2025_01_01);
    assert_eq!(windows[0].window_end, T_2025_01_01 + 3_600);
    assert_eq!(windows[0].entries.len(), 1);
    assert_eq!(windows[0].entries[0].relative_path, "a");

    assert_eq!(windows[1].window_start, T_2025_01_01 + 3_600);
    assert_eq!(windows[1].window_end, T_2025_01_01 + 2 * 3_600);
    assert_eq!(windows[1].entries[0].relative_path, "b");

    assert_eq!(windows[2].window_start, T_2025_01_01 + 2 * 3_600);
    assert_eq!(windows[2].window_end, T_2025_01_01 + 3 * 3_600);
    assert_eq!(windows[2].entries[0].relative_path, "c");
}

#[test]
fn entries_in_same_hour_collapse_into_one_window() {
    // Five entries spanning the same aligned hour → one window
    // regardless of arrival order.
    let entries = vec![
        staged_entry("a", "", 10, T_2025_01_01 + 5),
        staged_entry("b", "", 10, T_2025_01_01 + 100),
        staged_entry("c", "", 10, T_2025_01_01 + 3_599),
        staged_entry("d", "", 10, T_2025_01_01 + 500),
        staged_entry("e", "", 10, T_2025_01_01),
    ];
    let windows = plan_commit_windows(entries, ONE_HOUR, NO_CEILING).unwrap();
    assert_eq!(windows.len(), 1);
    assert_eq!(windows[0].window_start, T_2025_01_01);
    assert_eq!(windows[0].window_end, T_2025_01_01 + 3_600);
    assert_eq!(windows[0].entries.len(), 5);
}

#[test]
fn window_boundaries_are_wall_clock_aligned() {
    // An entry at T+0:45 lands in the `[T, T+1h)` bucket, not
    // in a bucket that starts at T+0:45. Alignment is the
    // invariant that lets repeated imports reproduce byte-
    // identical commits.
    let entries = vec![staged_entry("a", "", 10, T_2025_01_01 + 45 * 60)];
    let windows = plan_commit_windows(entries, ONE_HOUR, NO_CEILING).unwrap();
    assert_eq!(windows.len(), 1);
    assert_eq!(windows[0].window_start, T_2025_01_01);
    assert_eq!(windows[0].window_end, T_2025_01_01 + 3_600);
}

// ── Deletion handling ──────────────────────────────────────

#[test]
fn delete_markers_are_preserved_in_plan_commit_windows() {
    // Delete markers travel with the window so assemble can
    // decide what to do (emit a `git rm` for that path).
    // plan_commit_windows does not filter them.
    let entries = vec![
        staged_entry("keep.bin", "", 10, T_2025_01_01 + 30),
        delete_marker_entry("gone.bin", "v1", T_2025_01_01 + 60),
    ];
    let windows = plan_commit_windows(entries, ONE_HOUR, NO_CEILING).unwrap();
    assert_eq!(windows.len(), 1);
    assert_eq!(windows[0].entries.len(), 2);
    let gone = windows[0]
        .entries
        .iter()
        .find(|e| e.relative_path == "gone.bin")
        .unwrap();
    assert!(gone.is_delete_marker);
}

// ── --window 0 ─────────────────────────────────────────────

#[test]
fn zero_window_puts_each_distinct_timestamp_in_its_own_window() {
    // `--window 0` means "one commit per distinct
    // last_modified". Entries at the same instant share a
    // window because they're indistinguishable at human
    // resolution.
    let entries = vec![
        staged_entry("a", "", 10, 100),
        staged_entry("b", "", 10, 100),
        staged_entry("c", "", 10, 200),
        staged_entry("d", "", 10, 300),
    ];
    let windows = plan_commit_windows(entries, Duration::ZERO, NO_CEILING).unwrap();
    assert_eq!(windows.len(), 3);

    assert_eq!(windows[0].window_start, 100);
    assert_eq!(windows[0].window_end, 100);
    assert_eq!(windows[0].entries.len(), 2);

    assert_eq!(windows[1].window_start, 200);
    assert_eq!(windows[1].window_end, 200);
    assert_eq!(windows[1].entries.len(), 1);

    assert_eq!(windows[2].window_start, 300);
    assert_eq!(windows[2].window_end, 300);
    assert_eq!(windows[2].entries.len(), 1);
}

// ── plan_snapshot --at selection ──────────────────────────

#[test]
fn plan_snapshot_picks_latest_version_at_or_before_at() {
    // Key `a` has three versions; --at lands between v2 and
    // v3 → pick v2. Key `b` has a single version well before
    // --at → included as-is. Key `c`'s only version is after
    // --at → excluded.
    let entries = vec![
        staged_entry("a.bin", "v1", 10, 100),
        staged_entry("a.bin", "v2", 11, 200),
        staged_entry("a.bin", "v3", 12, 400),
        staged_entry("b.bin", "v1", 20, 50),
        staged_entry("c.bin", "v1", 30, 500),
    ];

    let window = plan_snapshot(entries, 300).unwrap();
    assert_eq!(window.window_start, 300);
    assert_eq!(window.window_end, 300);

    let paths: Vec<&str> = window
        .entries
        .iter()
        .map(|e| e.relative_path.as_str())
        .collect();
    assert_eq!(paths, vec!["b.bin", "a.bin"]);

    let a = window
        .entries
        .iter()
        .find(|e| e.relative_path == "a.bin")
        .unwrap();
    assert_eq!(a.version_id, "v2");
    assert_eq!(a.size, 11);
}

#[test]
fn plan_snapshot_drops_delete_markers() {
    // Key `a`'s latest version at `at` is a delete marker →
    // the key is not present in the commit tree.
    let entries = vec![
        staged_entry("a.bin", "v1", 10, 100),
        delete_marker_entry("a.bin", "v2", 200),
        staged_entry("b.bin", "v1", 20, 150),
    ];
    let window = plan_snapshot(entries, 300).unwrap();
    let paths: Vec<&str> = window
        .entries
        .iter()
        .map(|e| e.relative_path.as_str())
        .collect();
    assert_eq!(paths, vec!["b.bin"]);
}

// ── Commit ceiling ─────────────────────────────────────────

#[test]
fn commit_ceiling_exceeded_errors_with_counts() {
    // `--window 0` makes every distinct timestamp its own
    // commit; plant 5 timestamps with a ceiling of 3.
    let entries: Vec<ImportEntry> = (0..5)
        .map(|i| staged_entry("a", "", 10, 1_000 + i))
        .collect();

    let err = plan_commit_windows(entries, Duration::ZERO, 3).unwrap_err();
    match err {
        CrabError::ImportCommitCeilingExceeded { planned, ceiling } => {
            assert_eq!(planned, 5);
            assert_eq!(ceiling, 3);
        }
        other => panic!("expected ImportCommitCeilingExceeded, got {other:?}"),
    }
}

#[test]
fn commit_ceiling_at_exact_limit_succeeds() {
    // `planned == ceiling` is allowed — the error only fires
    // when the planner would exceed the ceiling.
    let entries: Vec<ImportEntry> = (0..3)
        .map(|i| staged_entry("a", "", 10, 1_000 + i))
        .collect();
    let windows = plan_commit_windows(entries, Duration::ZERO, 3).unwrap();
    assert_eq!(windows.len(), 3);
}

// ── Invalid history range ──────────────────────────────────

#[test]
fn validate_history_range_rejects_since_greater_than_until() {
    let err = validate_history_range(Some(1_000), Some(500)).unwrap_err();
    match err {
        CrabError::ImportInvalidHistoryRange { since, until } => {
            assert_eq!(since, "1000");
            assert_eq!(until, "500");
        }
        other => panic!("expected ImportInvalidHistoryRange, got {other:?}"),
    }
}

#[test]
fn validate_history_range_accepts_equal_bounds() {
    // A single-instant window is degenerate but not invalid.
    validate_history_range(Some(500), Some(500)).unwrap();
}

#[test]
fn validate_history_range_accepts_open_bounds() {
    validate_history_range(None, None).unwrap();
    validate_history_range(Some(100), None).unwrap();
    validate_history_range(None, Some(100)).unwrap();
}

// ── Empty entries ──────────────────────────────────────────

#[test]
fn empty_entries_returns_empty_vec_for_commit_windows() {
    // Documented behavior: `plan_commit_windows` treats empty
    // input as "no work to do" and returns `Ok(vec![])`. The
    // coordinator short-circuits before this in practice.
    let windows = plan_commit_windows(Vec::new(), ONE_HOUR, NO_CEILING).unwrap();
    assert!(windows.is_empty());
}

#[test]
fn empty_entries_errors_for_plan_snapshot() {
    // `plan_snapshot` returns a single CommitWindow; there is
    // no sensible "empty commit" answer, so surface Internal.
    let err = plan_snapshot(Vec::new(), 100).unwrap_err();
    assert!(matches!(err, CrabError::Internal(_)));
}

#[test]
fn empty_entries_errors_for_plan_flat_single_commit() {
    let err = plan_flat_single_commit(Vec::new()).unwrap_err();
    assert!(matches!(err, CrabError::Internal(_)));
}

// ── plan_flat_single_commit ────────────────────────────────

#[test]
fn plan_flat_single_commit_uses_oldest_start_newest_end() {
    // The commit timestamp is the oldest last_modified
    // (requirements.md open question #12). The end marker is
    // the newest. Entries are sorted.
    let entries = vec![
        staged_entry("z", "", 10, 500),
        staged_entry("a", "", 10, 100),
        staged_entry("m", "", 10, 300),
    ];
    let window = plan_flat_single_commit(entries).unwrap();
    assert_eq!(window.window_start, 100);
    assert_eq!(window.window_end, 500);
    assert_eq!(window.entries.len(), 3);
    let paths: Vec<&str> = window
        .entries
        .iter()
        .map(|e| e.relative_path.as_str())
        .collect();
    assert_eq!(paths, vec!["a", "m", "z"]);
}

// ── Ordering within a window ───────────────────────────────

#[test]
fn same_timestamp_different_keys_sort_alphabetically() {
    // Tie on last_modified → secondary key is relative_path,
    // ascending.
    let entries = vec![
        staged_entry("c", "", 10, 100),
        staged_entry("a", "", 10, 100),
        staged_entry("b", "", 10, 100),
    ];
    let windows = plan_commit_windows(entries, ONE_HOUR, NO_CEILING).unwrap();
    assert_eq!(windows.len(), 1);
    let paths: Vec<&str> = windows[0]
        .entries
        .iter()
        .map(|e| e.relative_path.as_str())
        .collect();
    assert_eq!(paths, vec!["a", "b", "c"]);
}

#[test]
fn same_key_same_timestamp_sorts_by_version_id_lexicographic() {
    // Tertiary key: version_id. S3 version ids are opaque
    // strings; lexicographic comparison is what makes reruns
    // stable.
    let entries = vec![
        staged_entry("k", "v3", 10, 100),
        staged_entry("k", "v1", 10, 100),
        staged_entry("k", "v2", 10, 100),
    ];
    let windows = plan_commit_windows(entries, ONE_HOUR, NO_CEILING).unwrap();
    assert_eq!(windows.len(), 1);
    let ids: Vec<&str> = windows[0]
        .entries
        .iter()
        .map(|e| e.version_id.as_str())
        .collect();
    assert_eq!(ids, vec!["v1", "v2", "v3"]);
}

// ── align_down ─────────────────────────────────────────────

#[test]
fn align_down_handles_zero_and_exact_multiples() {
    assert_eq!(align_down(0, 3_600), 0);
    assert_eq!(align_down(3_600, 3_600), 3_600);
    assert_eq!(align_down(7_200, 3_600), 7_200);
}

#[test]
fn align_down_rounds_positive_values_toward_negative_infinity() {
    assert_eq!(align_down(3_599, 3_600), 0);
    assert_eq!(align_down(7_199, 3_600), 3_600);
}

#[test]
fn align_down_rounds_negative_values_toward_negative_infinity() {
    // -1 belongs in the [-3600, 0) bucket, not the [0, 3600)
    // bucket. Rust's integer division rounds toward zero, so
    // we need explicit handling.
    assert_eq!(align_down(-1, 3_600), -3_600);
    assert_eq!(align_down(-3_600, 3_600), -3_600);
    assert_eq!(align_down(-3_601, 3_600), -7_200);
}
