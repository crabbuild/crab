use super::*;

fn temp_journal() -> (tempfile::TempDir, OptimizeXorbsJournal) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal.db");
    let journal = OptimizeXorbsJournal::open(&path).unwrap();
    (dir, journal)
}

#[test]
fn open_creates_schema() {
    let (_dir, journal) = temp_journal();
    // Verify tables exist by querying them.
    assert!(journal.active_run().unwrap().is_none());
}

#[test]
fn start_and_complete_run() {
    let (_dir, journal) = temp_journal();

    journal.start_run("run-001", r#"{"profile":"ml"}"#).unwrap();

    let run = journal.active_run().unwrap().unwrap();
    assert_eq!(run.run_id, "run-001");
    assert!(!run.aborted);
    assert!(run.completed_at.is_none());

    journal.complete_run("run-001").unwrap();
    // No active run after completion.
    assert!(journal.active_run().unwrap().is_none());
}

#[test]
fn abort_run() {
    let (_dir, journal) = temp_journal();

    journal.start_run("run-002", "{}").unwrap();
    journal.abort_run("run-002").unwrap();

    // Aborted runs are not active.
    assert!(journal.active_run().unwrap().is_none());
}

#[test]
fn source_lifecycle() {
    let (_dir, journal) = temp_journal();

    journal.start_run("run-003", "{}").unwrap();
    journal.insert_source("run-003", "xorb-aaa").unwrap();
    journal.insert_source("run-003", "xorb-bbb").unwrap();

    let pending = journal
        .sources_by_status("run-003", SourceStatus::Pending)
        .unwrap();
    assert_eq!(pending.len(), 2);

    journal
        .update_source_status(
            "run-003",
            "xorb-aaa",
            SourceStatus::Done,
            Some(r#"["dest-001"]"#),
        )
        .unwrap();

    journal
        .mark_corrupt("run-003", "xorb-bbb", "hash_mismatch", "bad hash")
        .unwrap();

    let counts = journal.count_by_status("run-003").unwrap();
    assert_eq!(counts.done, 1);
    assert_eq!(counts.corrupt, 1);
    assert_eq!(counts.pending, 0);
    assert_eq!(counts.total(), 2);
}

#[test]
fn insert_source_is_idempotent() {
    let (_dir, journal) = temp_journal();

    journal.start_run("run-004", "{}").unwrap();
    journal.insert_source("run-004", "xorb-aaa").unwrap();
    // Second insert is a no-op (INSERT OR IGNORE).
    journal.insert_source("run-004", "xorb-aaa").unwrap();

    let pending = journal
        .sources_by_status("run-004", SourceStatus::Pending)
        .unwrap();
    assert_eq!(pending.len(), 1);
}

#[test]
fn source_status_pages_follow_a_stable_cursor() {
    let (_dir, journal) = temp_journal();
    journal.start_run("run-page", "{}").unwrap();
    for source in ["xorb-a", "xorb-b", "xorb-c"] {
        journal.insert_source("run-page", source).unwrap();
    }

    let first = journal
        .sources_by_status_after("run-page", SourceStatus::Pending, Some(""), 2)
        .unwrap();
    assert_eq!(
        first
            .iter()
            .map(|row| row.src_xorb.as_str())
            .collect::<Vec<_>>(),
        vec!["xorb-a", "xorb-b"]
    );
    let second = journal
        .sources_by_status_after(
            "run-page",
            SourceStatus::Pending,
            Some(&first[1].src_xorb),
            2,
        )
        .unwrap();
    assert_eq!(second.len(), 1);
    assert_eq!(second[0].src_xorb, "xorb-c");
}

#[test]
fn schema_version_stored() {
    let (_dir, journal) = temp_journal();

    journal.start_run("run-005", "{}").unwrap();
    let run = journal.active_run().unwrap().unwrap();
    assert_eq!(run.schema_ver, SCHEMA_VERSION);
}

#[test]
fn legacy_migration_row_failure_rolls_back_version_and_all_source_updates() {
    let (directory, journal) = temp_journal();
    let path = directory.path().join("journal.db");
    journal.start_run("migration", "{}").unwrap();
    for source in ["source-a", "source-b", "unrelated"] {
        journal.insert_source("migration", source).unwrap();
        journal
            .update_source_status("migration", source, SourceStatus::Done, Some("[]"))
            .unwrap();
    }
    journal
        .conn
        .execute_batch(
            "UPDATE runs SET schema_ver = 1;
                 CREATE TRIGGER fail_migration BEFORE UPDATE OF status ON sources
                 WHEN NEW.status = 'pending' AND NEW.src_xorb = 'source-b'
                 BEGIN SELECT RAISE(ABORT, 'injected migration failure'); END;",
        )
        .unwrap();
    let error = journal
        .upgrade_legacy_run("migration", &["source-a".to_owned(), "source-b".to_owned()])
        .unwrap_err();
    let CrabError::Io(error) = error else {
        panic!("migration must preserve the SQLite source error");
    };
    assert!(
        std::error::Error::source(error.get_ref().unwrap())
            .unwrap()
            .is::<rusqlite::Error>()
    );
    drop(journal);
    let journal = OptimizeXorbsJournal::open(&path).unwrap();
    assert_eq!(journal.active_run().unwrap().unwrap().schema_ver, 1);
    let counts = journal.count_by_status("migration").unwrap();
    assert_eq!((counts.done, counts.pending), (3, 0));
    journal
        .conn
        .execute_batch("DROP TRIGGER fail_migration;")
        .unwrap();
    journal
        .upgrade_legacy_run("migration", &["source-a".to_owned(), "source-b".to_owned()])
        .unwrap();
    drop(journal);
    let journal = OptimizeXorbsJournal::open(&path).unwrap();
    assert_eq!(
        journal.active_run().unwrap().unwrap().schema_ver,
        SCHEMA_VERSION
    );
    let remaining = journal
        .sources_by_status("migration", SourceStatus::Done)
        .unwrap();
    assert_eq!(
        remaining
            .iter()
            .map(|row| row.src_xorb.as_str())
            .collect::<Vec<_>>(),
        vec!["unrelated"]
    );
}

#[test]
fn concurrent_run_detection() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal.db");

    let _j1 = OptimizeXorbsJournal::open(&path).unwrap();

    // Second open should fail with OptimizeXorbsAlreadyInProgress.
    let result = OptimizeXorbsJournal::open(&path);
    assert!(result.is_err(), "second journal open should fail");
}
