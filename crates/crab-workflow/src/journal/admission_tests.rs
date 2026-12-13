use super::*;

fn prepared() -> (tempfile::TempDir, Journal, Uuid) {
    let directory = tempfile::tempdir().unwrap();
    let journal = Journal::open(&directory.path().join("journal.db")).unwrap();
    let id = Uuid::now_v7();
    journal.insert_run_start(id, "test", "host").unwrap();
    journal.insert_stage_start(id, "train").unwrap();
    journal
        .transition(id, "train", 1, StageState::Resolved, "{}")
        .unwrap();
    journal
        .transition(id, "train", 1, StageState::CacheChecked, "{}")
        .unwrap();
    (directory, journal, id)
}

#[test]
fn admission_failure_rolls_back_hash_and_input_replacement() {
    let (_directory, journal, id) = prepared();
    let original = vec![(Some("dataset".into()), [1; 32])];
    journal
        .record_admission(id, "train", 1, &[2; 32], original.clone().into_iter())
        .unwrap();
    journal
        .conn
        .execute_batch(
            "CREATE TRIGGER reject_admission BEFORE INSERT ON stage_inputs
            WHEN NEW.input_path = 'reject' BEGIN SELECT RAISE(ABORT, 'rejected test input'); END;",
        )
        .unwrap();
    let next = vec![
        (Some("changed".into()), [3; 32]),
        (Some("reject".into()), [4; 32]),
    ];
    assert!(
        journal
            .record_admission(id, "train", 1, &[5; 32], next.into_iter())
            .is_err()
    );
    assert_eq!(
        (
            journal
                .latest_stage_row(id, "train")
                .unwrap()
                .unwrap()
                .stage_hash,
            journal.admitted_inputs(id, "train", 1, 2).unwrap()
        ),
        (Some([2; 32]), original)
    );
}

#[test]
fn replacing_a_stage_attempt_removes_its_admission() {
    let (_directory, journal, id) = prepared();
    journal
        .record_admission(id, "train", 1, &[2; 32], [(None, [1; 32])].into_iter())
        .unwrap();
    journal.insert_stage_start(id, "train").unwrap();
    assert_eq!(
        (
            journal
                .latest_stage_row(id, "train")
                .unwrap()
                .unwrap()
                .stage_hash,
            journal.admitted_inputs(id, "train", 1, 1).unwrap()
        ),
        (None, Vec::new())
    );
}

#[test]
fn opening_an_existing_v1_journal_adds_observations_without_changing_stage_rows() {
    let (directory, journal, id) = prepared();
    let original = journal.latest_stage_row(id, "train").unwrap().unwrap();
    journal
        .conn
        .execute_batch("DROP TABLE stage_inputs;")
        .unwrap();
    drop(journal);
    let journal = Journal::open(&directory.path().join("journal.db")).unwrap();
    let restored = journal.latest_stage_row(id, "train").unwrap().unwrap();
    assert_eq!(
        (
            journal.schema_version().unwrap(),
            restored.stage_name,
            restored.state,
            restored.payload_json
        ),
        (
            1,
            original.stage_name,
            original.state,
            original.payload_json
        )
    );
    assert!(
        journal
            .admitted_inputs(id, "train", 1, 1)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn admission_reads_reject_excess_rows_and_locations_before_materialization() {
    let (_directory, journal, id) = prepared();
    journal
        .record_admission(
            id,
            "train",
            1,
            &[1; 32],
            [(None, [2; 32]), (None, [3; 32])].into_iter(),
        )
        .unwrap();
    assert!(journal.admitted_inputs(id, "train", 1, 1).is_err());
    journal
        .record_admission(
            id,
            "train",
            1,
            &[1; 32],
            [(Some("x".repeat(4097)), [2; 32])].into_iter(),
        )
        .unwrap();
    assert!(journal.admitted_inputs(id, "train", 1, 2).is_err());
}
