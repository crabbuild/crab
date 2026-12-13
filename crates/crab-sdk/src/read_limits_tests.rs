use super::*;
use crate::{ErrorKind, ReadOptions};

#[test]
fn defaults_match_documented_owner_limits() {
    let expected = ReadLimits {
        max_logical_objects: 10_000,
        max_storage_requests: 20_000,
        max_fetched_bytes: 512 * 1024 * 1024,
        max_inflated_bytes: 512 * 1024 * 1024,
        max_depth: 1_024,
        max_entries: 100_000,
        max_history_commits: 10_000,
        max_diff_input_bytes: 32 * 1024 * 1024,
        max_diff_output_bytes: 8 * 1024 * 1024,
        max_blame_lines: 100_000,
        max_blame_comparison_cells: 4_000_000,
        max_archive_entries: 100_000,
        max_archive_bytes: 2 * 1024 * 1024 * 1024,
        max_response_bytes: 2 * 1024 * 1024 * 1024,
    };
    assert_eq!(ReadLimits::default(), expected);
    assert_eq!(
        expected.into_owner(),
        crab_remote_git::OperationLimits::default()
    );
}

#[test]
fn zero_limits_are_rejected_before_operation_admission() {
    let defaults = ReadLimits::default();
    let invalid = [
        ReadLimits {
            max_logical_objects: 0,
            ..defaults
        },
        ReadLimits {
            max_storage_requests: 0,
            ..defaults
        },
        ReadLimits {
            max_fetched_bytes: 0,
            ..defaults
        },
        ReadLimits {
            max_inflated_bytes: 0,
            ..defaults
        },
        ReadLimits {
            max_depth: 0,
            ..defaults
        },
        ReadLimits {
            max_entries: 0,
            ..defaults
        },
        ReadLimits {
            max_history_commits: 0,
            ..defaults
        },
        ReadLimits {
            max_diff_input_bytes: 0,
            ..defaults
        },
        ReadLimits {
            max_diff_output_bytes: 0,
            ..defaults
        },
        ReadLimits {
            max_blame_lines: 0,
            ..defaults
        },
        ReadLimits {
            max_blame_comparison_cells: 0,
            ..defaults
        },
        ReadLimits {
            max_archive_entries: 0,
            ..defaults
        },
        ReadLimits {
            max_archive_bytes: 0,
            ..defaults
        },
        ReadLimits {
            max_response_bytes: 0,
            ..defaults
        },
    ];
    for limits in invalid {
        let error = ReadOptions::default().with_limits(limits).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidInput, "{limits:?}");
    }
}

#[test]
fn invalid_durations_are_rejected_before_operation_admission() {
    for duration in [std::time::Duration::ZERO, std::time::Duration::MAX] {
        let error = ReadOptions::default().with_timeout(duration).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidInput);
    }
}
