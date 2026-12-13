use super::*;
use crab_workflow::StageState;
use tempfile::TempDir;

/// Build a journal at `.crab/workflow/runs/<run_id>/journal.db`
/// under `root` and return the opened handle so the test can
/// transition states without re-resolving the path.
fn seed_journal(root: &Path, run_id: Uuid) -> Journal {
    let path = root
        .join(".crab")
        .join("workflow")
        .join("runs")
        .join(run_id.to_string())
        .join("journal.db");
    let j = Journal::open(&path).unwrap();
    j.insert_run_start(run_id, "test", "host").unwrap();
    j
}

#[test]
fn ls_returns_empty_when_no_journals_exist() {
    let tmp = TempDir::new().unwrap();
    let args = LsArgs::default();
    // Exercise through the testable entry point so the
    // NotFound-on-runs-dir branch is covered.
    run_ls(&args, tmp.path(), OutputMode::Json).unwrap();

    // And verify the internal scanner directly.
    let summaries = collect_summaries(&runs_dir(tmp.path())).unwrap();
    assert!(summaries.is_empty());
}

#[test]
fn ls_lists_terminal_and_in_flight_runs_sorted_newest_first() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();

    let run_old = Uuid::now_v7();
    {
        let j = seed_journal(root, run_old);
        j.mark_run_outcome(run_old, RunOutcome::Success).unwrap();
    }
    // Bump the clock so the next UUIDv7 sorts strictly after.
    std::thread::sleep(std::time::Duration::from_millis(5));
    let run_new = Uuid::now_v7();
    {
        let _j = seed_journal(root, run_new);
        // Leave in-flight.
    }

    let summaries = collect_summaries(&runs_dir(root)).unwrap();
    assert_eq!(summaries.len(), 2);
    // Newest journal is the in-flight one we seeded last.
    assert_eq!(summaries[0].run_id, run_new.to_string());
    assert_eq!(summaries[0].outcome, "in_flight");
    assert_eq!(summaries[1].run_id, run_old.to_string());
    assert_eq!(summaries[1].outcome, "success");
}

#[test]
fn show_emits_one_row_per_stage_attempt() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let run_id = Uuid::now_v7();

    let j = seed_journal(root, run_id);
    j.insert_stage_start(run_id, "build").unwrap();
    j.transition(run_id, "build", 1, StageState::Resolved, "{}")
        .unwrap();
    j.transition(run_id, "build", 1, StageState::CacheChecked, "{}")
        .unwrap();

    let rows = j.all_stage_rows(run_id).unwrap();
    let run_row = j.run_row(run_id).unwrap();
    let payload = build_show_payload(run_id, run_row.as_ref(), &rows);
    assert_eq!(payload.run_id, run_id.to_string());
    assert_eq!(payload.outcome, "in_flight");
    assert_eq!(payload.stages.len(), 1);
    let row = &payload.stages[0];
    assert_eq!(row.stage, "build");
    assert_eq!(row.attempt, 1);
    // Latest recorded state wins (the journal stores one row
    // per attempt and transitions update in place).
    assert_eq!(row.state, StageState::CacheChecked.to_string());
}

#[test]
fn show_run_missing_returns_not_found() {
    let tmp = TempDir::new().unwrap();
    let args = ShowArgs {
        run_id: Uuid::now_v7().to_string(),
        json: false,
    };
    let err = run_show(&args, tmp.path(), OutputMode::Text).expect_err("missing journal must fail");
    assert!(matches!(err, CrabError::NotFound { .. }));
}

#[test]
fn show_rejects_malformed_run_id() {
    let tmp = TempDir::new().unwrap();
    let args = ShowArgs {
        run_id: "not-a-uuid".into(),
        json: false,
    };
    let err = run_show(&args, tmp.path(), OutputMode::Text).expect_err("non-UUID run_id must fail");
    assert!(matches!(err, CrabError::Configuration { .. }));
}

#[test]
fn gc_with_keep_1_removes_all_but_newest_terminal() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();

    // Three terminal journals, spaced out so their UUIDv7
    // timestamps sort distinctly.
    let mut terminal_ids = Vec::new();
    for _ in 0..3 {
        let run_id = Uuid::now_v7();
        let j = seed_journal(root, run_id);
        j.mark_run_outcome(run_id, RunOutcome::Success).unwrap();
        terminal_ids.push(run_id);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }

    let args = GcArgs {
        keep: 1,
        dry_run: false,
        json: false,
    };
    let payload = run_gc(&args, root, OutputMode::Json).unwrap();

    // Kept the newest terminal journal; removed the other two.
    assert_eq!(payload.kept.len(), 1);
    assert_eq!(payload.kept[0], terminal_ids[2].to_string());
    assert_eq!(payload.removed.len(), 2);
    assert!(payload.removed.contains(&terminal_ids[0].to_string()));
    assert!(payload.removed.contains(&terminal_ids[1].to_string()));

    // Filesystem matches the decision.
    let runs = runs_dir(root);
    assert!(runs.join(terminal_ids[2].to_string()).exists());
    assert!(!runs.join(terminal_ids[0].to_string()).exists());
    assert!(!runs.join(terminal_ids[1].to_string()).exists());
}

#[test]
fn gc_never_removes_in_flight_journals() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();

    // One in-flight journal; no terminal journals.
    let in_flight = Uuid::now_v7();
    let _j = seed_journal(root, in_flight);

    let args = GcArgs {
        keep: 0,
        dry_run: false,
        json: false,
    };
    let payload = run_gc(&args, root, OutputMode::Json).unwrap();
    assert!(payload.removed.is_empty());
    assert_eq!(payload.in_flight, vec![in_flight.to_string()]);
    // Journal directory still exists.
    assert!(runs_dir(root).join(in_flight.to_string()).exists());
}

#[cfg(unix)]
#[test]
fn gc_ignores_symlinked_run_directories() {
    let tmp = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    let run_id = Uuid::now_v7();
    let outside_journal = outside.path().join("journal.db");
    let journal = Journal::open(&outside_journal).unwrap();
    journal.insert_run_start(run_id, "test", "host").unwrap();
    journal
        .mark_run_outcome(run_id, RunOutcome::Success)
        .unwrap();
    let runs = runs_dir(tmp.path());
    fs::create_dir_all(&runs).unwrap();
    std::os::unix::fs::symlink(outside.path(), runs.join(run_id.to_string())).unwrap();

    let payload = run_gc(
        &GcArgs {
            keep: 0,
            dry_run: false,
            json: false,
        },
        tmp.path(),
        OutputMode::Json,
    )
    .unwrap();

    assert!(payload.removed.is_empty());
    assert!(outside_journal.exists());
}

#[test]
fn gc_dry_run_preserves_filesystem() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();

    let run_id = Uuid::now_v7();
    let j = seed_journal(root, run_id);
    j.mark_run_outcome(run_id, RunOutcome::Failure).unwrap();
    drop(j);

    let args = GcArgs {
        keep: 0,
        dry_run: true,
        json: false,
    };
    let payload = run_gc(&args, root, OutputMode::Json).unwrap();
    assert_eq!(payload.removed, vec![run_id.to_string()]);
    // Directory is still on disk because of --dry-run.
    assert!(runs_dir(root).join(run_id.to_string()).exists());
}

#[test]
fn gc_honors_cancellation_before_scanning_or_deleting() {
    let tmp = TempDir::new().unwrap();
    let cancel = CancellationToken::new();
    cancel.cancel();

    let error = run_gc_with_cancel(
        &GcArgs {
            keep: 0,
            dry_run: false,
            json: false,
        },
        tmp.path(),
        OutputMode::Json,
        &cancel,
    )
    .unwrap_err();
    assert!(matches!(error, CrabError::Cancelled));
}

#[test]
fn decide_gc_partitions_terminal_and_in_flight_cleanly() {
    // Pure unit test — no sqlite required. Exercises the
    // partition/retain logic end-to-end at minimal cost.
    let summaries = vec![
        JournalSummary {
            run_id: "r-new-term".into(),
            started_at: Some(300),
            outcome: "success".into(),
        },
        JournalSummary {
            run_id: "r-mid-inflight".into(),
            started_at: Some(200),
            outcome: "in_flight".into(),
        },
        JournalSummary {
            run_id: "r-old-term".into(),
            started_at: Some(100),
            outcome: "aborted".into(),
        },
    ];
    let decision = decide_gc(summaries, 1);
    assert_eq!(decision.kept, vec!["r-new-term"]);
    assert_eq!(decision.removed, vec!["r-old-term"]);
    assert_eq!(decision.in_flight, vec!["r-mid-inflight"]);
}

#[test]
fn decide_gc_keeps_all_when_terminal_count_is_at_or_below_keep() {
    let summaries = vec![
        JournalSummary {
            run_id: "r1".into(),
            started_at: Some(200),
            outcome: "success".into(),
        },
        JournalSummary {
            run_id: "r2".into(),
            started_at: Some(100),
            outcome: "failure".into(),
        },
    ];
    let decision = decide_gc(summaries, 5);
    assert_eq!(decision.kept, vec!["r1", "r2"]);
    assert!(decision.removed.is_empty());
}
