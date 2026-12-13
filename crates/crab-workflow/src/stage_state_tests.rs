use super::*;
use std::collections::HashSet;

#[test]
fn sql_tags_are_stable_and_unique() {
    let mut seen = HashSet::new();
    for &state in StageState::ALL {
        let tag = state.sql_tag();
        assert!(seen.insert(tag), "duplicate tag {tag} on {state}");
        assert_eq!(StageState::from_sql_tag(tag), Some(state));
    }
    assert_eq!(seen.len(), StageState::ALL.len());
    assert_eq!(StageState::from_sql_tag(200), None);
}

#[test]
fn legal_transitions_accepted() {
    let happy_path = [
        StageState::Resolving,
        StageState::Resolved,
        StageState::CacheChecked,
        StageState::Running,
        StageState::Produced,
        StageState::Hashed,
        StageState::Staged,
        StageState::EntryWritten,
        StageState::RefPublished,
        StageState::LockfileUpdated,
        StageState::Committed,
    ];
    for pair in happy_path.windows(2) {
        assert!(
            pair[0].can_transition_to(pair[1]),
            "expected {} to {} legal",
            pair[0],
            pair[1]
        );
    }
}

#[test]
fn illegal_transitions_rejected() {
    let legal: HashSet<(StageState, StageState)> = LEGAL_TRANSITIONS.iter().copied().collect();
    for &from in StageState::ALL {
        for &to in StageState::ALL {
            let expected = legal.contains(&(from, to));
            assert_eq!(
                from.can_transition_to(to),
                expected,
                "{} to {} should be {}",
                from,
                to,
                if expected { "legal" } else { "illegal" }
            );
        }
    }
}

#[test]
fn terminal_states_accept_nothing() {
    for terminal in [
        StageState::Committed,
        StageState::Failed,
        StageState::Aborted,
    ] {
        for &next in StageState::ALL {
            assert!(
                !terminal.can_transition_to(next),
                "terminal {terminal} should not transition to {next}"
            );
        }
    }
}

#[test]
fn no_self_transitions() {
    for &state in StageState::ALL {
        assert!(
            !state.can_transition_to(state),
            "self-transition {state} to {state} must be rejected"
        );
    }
}

#[test]
fn display_matches_variant_name() {
    assert_eq!(StageState::Resolving.to_string(), "Resolving");
    assert_eq!(StageState::Resolved.to_string(), "Resolved");
    assert_eq!(StageState::CacheChecked.to_string(), "CacheChecked");
    assert_eq!(StageState::Running.to_string(), "Running");
    assert_eq!(StageState::Produced.to_string(), "Produced");
    assert_eq!(StageState::Hashed.to_string(), "Hashed");
    assert_eq!(StageState::Staged.to_string(), "Staged");
    assert_eq!(StageState::EntryWritten.to_string(), "EntryWritten");
    assert_eq!(StageState::RefPublished.to_string(), "RefPublished");
    assert_eq!(StageState::LockfileUpdated.to_string(), "LockfileUpdated");
    assert_eq!(StageState::Committed.to_string(), "Committed");
    assert_eq!(StageState::Failed.to_string(), "Failed");
    assert_eq!(StageState::Aborted.to_string(), "Aborted");
}

#[test]
fn serde_roundtrip_via_string() {
    let json = serde_json::to_value(StageState::Resolved).unwrap();
    assert_eq!(json, serde_json::json!("Resolved"));
    let parsed: StageState = serde_json::from_value(json).unwrap();
    assert_eq!(parsed, StageState::Resolved);

    for &state in StageState::ALL {
        let encoded = serde_json::to_value(state).unwrap();
        assert_eq!(encoded, serde_json::json!(state.to_string()));
        let decoded: StageState = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded, state);
    }
}
