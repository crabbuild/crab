use std::collections::HashSet;
use std::thread;
use std::time::Duration;

use super::*;

#[test]
fn new_v7_produces_version_seven() {
    let id = ExperimentId::new_v7();
    assert_eq!(id.as_uuid().get_version_num(), 7);
}

#[test]
fn new_v7_ids_sort_in_chronological_order_as_strings() {
    let mut ids = Vec::with_capacity(10);
    for _ in 0..10 {
        ids.push(ExperimentId::new_v7());
        thread::sleep(Duration::from_millis(2));
    }

    let as_strings: Vec<String> = ids.iter().map(ToString::to_string).collect();
    let mut sorted = as_strings.clone();
    sorted.sort();

    assert_eq!(as_strings, sorted);
    let distinct: HashSet<&String> = as_strings.iter().collect();
    assert_eq!(distinct.len(), 10);
}

#[test]
fn display_and_from_str_round_trip() {
    let id = ExperimentId::new_v7();
    let s = id.to_string();
    let parsed: ExperimentId = s.parse().expect("canonical form must round-trip");
    assert_eq!(id, parsed);
    assert_eq!(s, parsed.to_string());
}

#[test]
fn from_str_rejects_too_short() {
    let err = ExperimentId::from_str("abc").unwrap_err();
    assert!(matches!(err, WorkflowError::ExperimentIdInvalid { .. }));
}

#[test]
fn from_str_rejects_non_hex() {
    let err = ExperimentId::from_str("01931b9e-4b3c-7b2a-b9f0-zzzzzzzzzzzz").unwrap_err();
    assert!(matches!(err, WorkflowError::ExperimentIdInvalid { .. }));
}

#[test]
fn from_str_rejects_uppercase() {
    let id = ExperimentId::new_v7();
    let upper = id.to_string().to_ascii_uppercase();
    let err = ExperimentId::from_str(&upper).unwrap_err();
    assert!(matches!(err, WorkflowError::ExperimentIdInvalid { .. }));
}

#[test]
fn from_str_rejects_non_v7_uuid() {
    let v4 = "f47ac10b-58cc-4372-a567-0e02b2c3d479";
    let err = ExperimentId::from_str(v4).unwrap_err();
    match err {
        WorkflowError::ExperimentIdInvalid { raw, reason } => {
            assert_eq!(raw, v4);
            assert!(reason.contains("UUIDv7"), "reason was: {reason}");
        }
        other => panic!("wrong variant: {other}"),
    }
}

#[test]
fn serde_round_trip_uses_canonical_string() {
    let id = ExperimentId::new_v7();
    let json = serde_json::to_string(&id).expect("serialize must succeed");
    assert_eq!(json, format!("\"{id}\""));

    let back: ExperimentId = serde_json::from_str(&json).expect("deserialize must succeed");
    assert_eq!(back, id);
}

#[test]
fn serde_rejects_non_v7_uuid() {
    let v4_json = "\"f47ac10b-58cc-4372-a567-0e02b2c3d479\"";
    let res: std::result::Result<ExperimentId, _> = serde_json::from_str(v4_json);
    assert!(res.is_err());
    assert!(res.unwrap_err().to_string().contains("UUIDv7"));
}
