use super::*;

const SCOPE: Scope = Scope {
    ownership: 1,
    placement: 2,
};

fn enabled() -> State {
    State {
        settings: Some(Settings {
            actor: Identity {
                issuer: "local".into(),
                subject: "alice".into(),
                name: "Alice".into(),
            },
            reference: Some("refs/heads/dev".into()),
            retention: Some(IcebergRetention {
                min_snapshots: 2,
                max_snapshot_age_hours: 24,
            }),
            compact: true,
        }),
        next_ms: DAY_MS,
        ..State::default()
    }
}

fn append(id: u128) -> ScheduleInput {
    ScheduleInput {
        scope: SCOPE,
        reference: "refs/heads/dev".into(),
        default_reference: "refs/heads/main".into(),
        targets: vec![Target {
            table: Uuid::from_u128(id),
            namespace: vec!["analytics".into()],
            name: format!("events_{id}"),
        }],
    }
}

fn claim() -> ClaimInput {
    ClaimInput {
        scope: SCOPE,
        lease: Uuid::now_v7(),
        reference: "refs/heads/main".into(),
    }
}

#[test]
fn table_jobs_coalesce_without_starving_a_continuous_writer() {
    let mut state = enabled();
    assert!(state.schedule(append(1), 0).unwrap());
    assert!(state.schedule(append(2), 1).unwrap());
    assert!(!state.schedule(append(1), 2).unwrap());
    assert_eq!(state.due(), Some(COMPACT_DELAY_MS));
    assert!(state.claim(claim(), COMPACT_DELAY_MS - 1).is_none());
    let run = state.claim(claim(), COMPACT_DELAY_MS).unwrap();
    assert!(run.retention.is_none());
    assert_eq!(run.target.unwrap().table, Uuid::from_u128(1));
    assert!(state.schedule(append(1), COMPACT_DELAY_MS + 1).unwrap());
    let next = state.claim(claim(), COMPACT_DELAY_MS + 1).unwrap();
    assert_eq!(next.target.unwrap().table, Uuid::from_u128(2));
    assert_eq!(state.next_ms, DAY_MS);
}

#[test]
fn lease_replacement_resumes_the_same_table_and_preserves_new_work() {
    let mut state = enabled();
    state.schedule(append(3), 0).unwrap();
    let run = state.claim(claim(), COMPACT_DELAY_MS).unwrap();
    state.run = Some(run.clone());
    state.schedule(append(3), COMPACT_DELAY_MS + 1).unwrap();
    let mut state: State = serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
    assert!(state.claim(claim(), run.until_ms - 1).is_none());
    let recovery = state.claim(claim(), run.until_ms).unwrap();
    assert_eq!(run.id, recovery.id);
    assert_ne!(run.lease, recovery.lease);
    assert_eq!(recovery.target.unwrap().table, Uuid::from_u128(3));
    assert_eq!(state.pending.len(), 1);
}

#[test]
fn disabled_and_unrelated_branches_never_enqueue_compaction() {
    assert!(!State::default().schedule(append(1), 0).unwrap());
    let mut state = enabled();
    let mut other = append(2);
    other.reference = "refs/heads/main".into();
    assert!(!state.schedule(other, 0).unwrap());
    assert_eq!(state.due(), Some(DAY_MS));
}

#[test]
fn queue_overflow_brings_forward_reconciliation_within_the_document_budget() {
    let mut state = enabled();
    let mut input = append(1);
    input.targets = (1..1000).flat_map(|id| append(id).targets).collect();
    assert!(state.schedule(input, 0).unwrap());
    assert_eq!(state.next_ms, COMPACT_DELAY_MS);
    assert!(serde_json::to_vec(&state.pending).unwrap().len() <= QUEUE_BYTES);
}

#[test]
fn only_the_current_lease_can_schedule_a_follow_up_from_a_receipt() {
    let mut state = enabled();
    let run = state.claim(claim(), DAY_MS).unwrap();
    let lease = run.lease;
    state.run = Some(run);
    let finish = |lease| FinishInput {
        scope: SCOPE,
        lease,
        result: Ok(Counts {
            expired_snapshots: None,
            compacted_files: Some(512),
            rewrite: None,
            follow_up: append(9).targets.pop(),
        }),
    };
    assert!(!state.finish(finish(Uuid::now_v7()), DAY_MS).unwrap());
    assert!(state.pending.is_empty());
    assert!(state.finish(finish(lease), DAY_MS).unwrap());
    assert_eq!(state.due(), Some(DAY_MS + COMPACT_DELAY_MS));
    let job = state.claim(claim(), DAY_MS + COMPACT_DELAY_MS).unwrap();
    assert_eq!(job.target.unwrap().table, Uuid::from_u128(9));
    assert_eq!(state.next_ms, 2 * DAY_MS);
}

#[test]
fn changed_default_branch_discards_old_work_without_expiring_snapshots_early() {
    let mut state = enabled();
    state.settings.as_mut().unwrap().reference = None;
    let mut input = append(1);
    input.default_reference.clone_from(&input.reference);
    assert!(state.schedule(input, 0).unwrap());
    assert!(state.claim(claim(), COMPACT_DELAY_MS).is_none());
    assert_eq!(state.due(), Some(DAY_MS));
}

#[test]
fn replacement_owner_prioritizes_writers_then_resumes_the_same_run_once() {
    let mut state = enabled();
    let mut run = state.claim(claim(), DAY_MS).unwrap();
    run.epoch = Some(4);
    run.observe_owner(4);
    assert_eq!(run.until_ms, DAY_MS + LEASE_MS);
    run.observe_owner(5);
    run.observe_owner(6);
    let id = run.id;
    state.run = Some(run);
    assert!(state.claim(claim(), DAY_MS + 59_999).is_none());
    let resumed = state.claim(claim(), DAY_MS + 60_000).unwrap();
    assert_eq!(resumed.id, id);
    assert_eq!(resumed.until_ms, DAY_MS + 60_000 + LEASE_MS);
}
