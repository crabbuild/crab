use super::*;

#[test]
fn ship_timings_format_text_all_phases() {
    let timings = ShipTimings {
        staging_ms: 2100,
        commit_ms: 150,
        push_ms: Some(4300),
    };
    let text = timings.format_text();
    assert_eq!(text, "Staged in 2.1s, Committed in 0.1s, Pushed in 4.3s");
}

#[test]
fn nothing_to_commit_detection_checks_stdout_and_stderr() {
    assert!(is_nothing_to_commit(
        "On branch main\nnothing to commit, working tree clean\n",
        ""
    ));
    assert!(is_nothing_to_commit("", "no changes added to commit\n"));
    assert!(!is_nothing_to_commit(
        "",
        "fatal: unable to auto-detect email address\n"
    ));
}

#[test]
fn ship_timings_format_text_no_push() {
    let timings = ShipTimings {
        staging_ms: 1000,
        commit_ms: 500,
        push_ms: None,
    };
    let text = timings.format_text();
    assert_eq!(text, "Staged in 1.0s, Committed in 0.5s");
    assert!(!text.contains("Pushed"));
}

#[test]
fn ship_timings_format_text_zero_values() {
    let timings = ShipTimings {
        staging_ms: 0,
        commit_ms: 0,
        push_ms: Some(0),
    };
    let text = timings.format_text();
    assert_eq!(text, "Staged in 0.0s, Committed in 0.0s, Pushed in 0.0s");
}

#[test]
fn ship_timings_format_text_sub_second() {
    let timings = ShipTimings {
        staging_ms: 50,
        commit_ms: 10,
        push_ms: Some(200),
    };
    let text = timings.format_text();
    // 50ms = 0.1s (rounded), 10ms = 0.0s, 200ms = 0.2s
    assert!(text.contains("Staged in 0.1s"));
    assert!(text.contains("Committed in 0.0s"));
    assert!(text.contains("Pushed in 0.2s"));
}

#[test]
fn ship_timings_total_ms_with_push() {
    let timings = ShipTimings {
        staging_ms: 1000,
        commit_ms: 200,
        push_ms: Some(3000),
    };
    assert_eq!(timings.total_ms(), 4200);
}

#[test]
fn ship_timings_total_ms_without_push() {
    let timings = ShipTimings {
        staging_ms: 1000,
        commit_ms: 200,
        push_ms: None,
    };
    assert_eq!(timings.total_ms(), 1200);
}

#[test]
fn ship_timing_payload_from_timings() {
    let timings = ShipTimings {
        staging_ms: 2100,
        commit_ms: 150,
        push_ms: Some(4300),
    };
    let payload = ShipTimingPayload::from(&timings);
    assert_eq!(payload.staging_ms, 2100);
    assert_eq!(payload.commit_ms, 150);
    assert_eq!(payload.push_ms, Some(4300));
    assert_eq!(payload.total_ms, 6550);
}

#[test]
fn ship_timing_payload_no_push() {
    let timings = ShipTimings {
        staging_ms: 1000,
        commit_ms: 500,
        push_ms: None,
    };
    let payload = ShipTimingPayload::from(&timings);
    assert_eq!(payload.push_ms, None);
    assert_eq!(payload.total_ms, 1500);
}

#[test]
fn ship_timing_payload_serializes_correctly() {
    let payload = ShipTimingPayload {
        staging_ms: 2100,
        commit_ms: 150,
        push_ms: Some(4300),
        total_ms: 6550,
    };
    let json = serde_json::to_value(&payload).unwrap();
    assert_eq!(json["staging_ms"], 2100);
    assert_eq!(json["commit_ms"], 150);
    assert_eq!(json["push_ms"], 4300);
    assert_eq!(json["total_ms"], 6550);
}

#[test]
fn ship_timing_payload_omits_push_ms_when_none() {
    let payload = ShipTimingPayload {
        staging_ms: 1000,
        commit_ms: 500,
        push_ms: None,
        total_ms: 1500,
    };
    let json = serde_json::to_value(&payload).unwrap();
    assert_eq!(json["staging_ms"], 1000);
    assert_eq!(json["commit_ms"], 500);
    assert!(json.get("push_ms").is_none());
    assert_eq!(json["total_ms"], 1500);
}

#[test]
fn ship_timing_format_one_decimal_place() {
    // Verify the format always produces one decimal place
    let timings = ShipTimings {
        staging_ms: 1234,
        commit_ms: 5678,
        push_ms: Some(9012),
    };
    let text = timings.format_text();
    // 1234ms = 1.2s, 5678ms = 5.7s, 9012ms = 9.0s
    assert!(text.contains("1.2s"));
    assert!(text.contains("5.7s"));
    assert!(text.contains("9.0s"));
}
