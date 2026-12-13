use super::*;
use tempfile::TempDir;

fn open_journal() -> (TempDir, Journal) {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("journal.db");
    let j = Journal::open(&path).unwrap();
    (tmp, j)
}

#[test]
fn schema_version_seeded_on_first_open() {
    let (_tmp, j) = open_journal();
    assert_eq!(j.schema_version().unwrap(), SCHEMA_VERSION);
}

#[test]
fn open_then_reopen_preserves_state() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("journal.db");
    let run_id = Uuid::now_v7();

    {
        let j = Journal::open(&path).unwrap();
        j.insert_run_start(run_id, "test", "host").unwrap();
        j.insert_stage_start(run_id, "train").unwrap();
    }

    let j2 = Journal::open(&path).unwrap();
    assert_eq!(j2.schema_version().unwrap(), SCHEMA_VERSION);
    let rows = j2.stages_not_committed(run_id).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].stage_name, "train");
    assert_eq!(rows[0].state, StageState::Resolving);
}

#[test]
fn transition_enforces_legal_moves() {
    let (_tmp, j) = open_journal();
    let run_id = Uuid::now_v7();
    j.insert_run_start(run_id, "test", "host").unwrap();
    j.insert_stage_start(run_id, "train").unwrap();

    // Resolving → Resolved is legal.
    j.transition(run_id, "train", 1, StageState::Resolved, "{}")
        .expect("legal transition");

    // Resolved → Committed is not.
    let err = j
        .transition(run_id, "train", 1, StageState::Committed, "{}")
        .expect_err("illegal transition should fail");
    assert!(matches!(
        err,
        CrabError::WorkflowStateTransitionIllegal { .. }
    ));

    // But the DB row is untouched after the rejection.
    let rows = j.stages_not_committed(run_id).unwrap();
    assert_eq!(rows[0].state, StageState::Resolved);
}

#[test]
fn stages_not_committed_filters_terminals() {
    let (_tmp, j) = open_journal();
    let run_id = Uuid::now_v7();
    j.insert_run_start(run_id, "test", "host").unwrap();

    j.insert_stage_start(run_id, "a").unwrap();
    j.insert_stage_start(run_id, "b").unwrap();

    // Walk `a` all the way to Committed.
    for step in [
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
    ] {
        j.transition(run_id, "a", 1, step, "{}").unwrap();
    }

    // Leave `b` pending.
    let rows = j.stages_not_committed(run_id).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].stage_name, "b");
}

#[test]
fn mark_run_outcome_records_terminal_state() {
    let (_tmp, j) = open_journal();
    let run_id = Uuid::now_v7();
    j.insert_run_start(run_id, "test", "host").unwrap();

    assert_eq!(j.run_outcome(run_id).unwrap(), None);
    j.mark_run_outcome(run_id, RunOutcome::Success).unwrap();
    assert_eq!(j.run_outcome(run_id).unwrap(), Some(RunOutcome::Success));
}

#[test]
fn latest_stage_row_returns_none_for_missing_stage() {
    let (_tmp, j) = open_journal();
    let run_id = Uuid::now_v7();
    j.insert_run_start(run_id, "test", "host").unwrap();
    assert!(j.latest_stage_row(run_id, "ghost").unwrap().is_none());
}

#[test]
fn latest_stage_row_reflects_current_state() {
    let (_tmp, j) = open_journal();
    let run_id = Uuid::now_v7();
    j.insert_run_start(run_id, "test", "host").unwrap();
    j.insert_stage_start(run_id, "train").unwrap();
    j.transition(run_id, "train", 1, StageState::Resolved, "{}")
        .unwrap();

    let row = j
        .latest_stage_row(run_id, "train")
        .unwrap()
        .expect("row should exist");
    assert_eq!(row.stage_name, "train");
    assert_eq!(row.attempt, 1);
    assert_eq!(row.state, StageState::Resolved);
}
