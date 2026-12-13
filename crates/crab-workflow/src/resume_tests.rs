use super::*;
use std::fs;
use tempfile::TempDir;

#[test]
fn resolving_is_discarded() {
    assert_eq!(
        decide(
            StageState::Resolving,
            FsState::default(),
            CliFlags::default()
        ),
        ResumeAction::Discard
    );
}

#[test]
fn resolved_restarts() {
    assert_eq!(
        decide(
            StageState::Resolved,
            FsState::default(),
            CliFlags::default()
        ),
        ResumeAction::RestartFromResolved
    );
    assert_eq!(
        decide(
            StageState::CacheChecked,
            FsState::default(),
            CliFlags::default()
        ),
        ResumeAction::RestartFromResolved
    );
}

#[test]
fn running_with_alive_pid_restarts_by_default() {
    let fs = FsState {
        child_pid_alive: true,
        ..FsState::default()
    };
    assert_eq!(
        decide(StageState::Running, fs, CliFlags::default()),
        ResumeAction::RestartFromResolved
    );
}

#[test]
fn running_with_dead_pid_and_trust_flag_resumes() {
    let fs = FsState {
        child_pid_alive: false,
        outs_match_journal: true,
        ..FsState::default()
    };
    let cli = CliFlags {
        resume_trust_outputs: true,
        ..CliFlags::default()
    };
    assert_eq!(
        decide(StageState::Running, fs, cli),
        ResumeAction::ResumeFromProduced
    );
}

#[test]
fn produced_matching_fs_resumes() {
    let fs = FsState {
        outs_match_journal: true,
        ..FsState::default()
    };
    assert_eq!(
        decide(StageState::Produced, fs, CliFlags::default()),
        ResumeAction::ResumeFromProduced
    );
}

#[test]
fn produced_drifted_restarts() {
    let fs = FsState {
        outs_match_journal: false,
        ..FsState::default()
    };
    assert_eq!(
        decide(StageState::Produced, fs, CliFlags::default()),
        ResumeAction::RestartFromResolved
    );
}

#[test]
fn staged_with_xorbs_resumes_to_entry_written() {
    let fs = FsState {
        staged_xorbs_present: true,
        ..FsState::default()
    };
    assert_eq!(
        decide(StageState::Staged, fs, CliFlags::default()),
        ResumeAction::ResumeFromEntryWritten
    );
}

#[test]
fn staged_without_xorbs_restarts() {
    let fs = FsState {
        staged_xorbs_present: false,
        ..FsState::default()
    };
    assert_eq!(
        decide(StageState::Staged, fs, CliFlags::default()),
        ResumeAction::RestartFromResolved
    );
}

#[test]
fn entry_written_and_ref_published_resume_publication_steps() {
    assert_eq!(
        decide(
            StageState::EntryWritten,
            FsState::default(),
            CliFlags::default()
        ),
        ResumeAction::ResumeFromRefPublished
    );
    assert_eq!(
        decide(
            StageState::RefPublished,
            FsState::default(),
            CliFlags::default()
        ),
        ResumeAction::ResumeFromRefPublished
    );
}

#[test]
fn lockfile_updated_restarts_before_materialized_commit() {
    assert_eq!(
        decide(
            StageState::LockfileUpdated,
            FsState::default(),
            CliFlags::default()
        ),
        ResumeAction::RestartFromResolved
    );
}

#[test]
fn terminal_states_are_skipped_without_force() {
    for state in [
        StageState::Committed,
        StageState::Failed,
        StageState::Aborted,
    ] {
        assert_eq!(
            decide(state, FsState::default(), CliFlags::default()),
            ResumeAction::AlreadyTerminal
        );
    }
}

#[test]
fn force_restarts_terminal_states() {
    let cli = CliFlags {
        force: true,
        ..CliFlags::default()
    };
    for state in [
        StageState::Committed,
        StageState::Failed,
        StageState::Aborted,
    ] {
        assert_eq!(
            decide(state, FsState::default(), cli),
            ResumeAction::RestartFromResolved
        );
    }
}

#[test]
fn sweep_removes_orphan_sidecars() {
    let tmp = TempDir::new().unwrap();
    let workdir = tmp.path();

    let active = Uuid::now_v7();
    let orphan = Uuid::now_v7();

    let active_path = workdir.join(format!("out.txt.crab.tmp.{active}"));
    let orphan_path = workdir.join(format!("out.txt.crab.tmp.{orphan}"));
    fs::write(&active_path, b"a").unwrap();
    fs::write(&orphan_path, b"o").unwrap();

    let removed = sweep_orphan_sidecars(workdir, &[active]).unwrap();
    assert_eq!(removed, 1);
    assert!(active_path.exists(), "active sidecar should survive");
    assert!(!orphan_path.exists(), "orphan sidecar should be removed");
}

#[test]
fn sweep_recurses_into_subdirs() {
    let tmp = TempDir::new().unwrap();
    let sub = tmp.path().join("nested");
    fs::create_dir_all(&sub).unwrap();
    let orphan = Uuid::now_v7();
    let path = sub.join(format!("x.crab.tmp.{orphan}"));
    fs::write(&path, b"o").unwrap();

    let removed = sweep_orphan_sidecars(tmp.path(), &[]).unwrap();
    assert_eq!(removed, 1);
    assert!(!path.exists());
}

#[test]
fn sweep_ignores_non_sidecar_files() {
    let tmp = TempDir::new().unwrap();
    let normal = tmp.path().join("regular.txt");
    fs::write(&normal, b"x").unwrap();
    let removed = sweep_orphan_sidecars(tmp.path(), &[]).unwrap();
    assert_eq!(removed, 0);
    assert!(normal.exists());
}

#[test]
fn sweep_preserves_unrecognized_sidecar_names() {
    let tmp = TempDir::new().unwrap();
    let file = tmp.path().join("notes.crab.tmp.not-a-run-id");
    let directory = tmp.path().join("archive.crab.tmp.");
    fs::write(&file, b"user file").unwrap();
    fs::create_dir(&directory).unwrap();
    fs::write(directory.join("data"), b"user data").unwrap();
    assert_eq!(sweep_orphan_sidecars(tmp.path(), &[]).unwrap(), 0);
    assert_eq!(fs::read(file).unwrap(), b"user file");
    assert_eq!(fs::read(directory.join("data")).unwrap(), b"user data");
}

#[test]
fn sweep_handles_missing_workdir() {
    let tmp = TempDir::new().unwrap();
    let missing = tmp.path().join("does-not-exist");
    let removed = sweep_orphan_sidecars(&missing, &[]).unwrap();
    assert_eq!(removed, 0);
}

// --- walk_dag: multi-stage resume ---

use crate::journal::Journal;
use crate::stage::{Cmd, Dep, EnvSpec, Out, OutKind, Resources, Stage, StageName};
use crate::{Defaults, Workflow};
use std::collections::BTreeMap;
use std::path::PathBuf;

fn mk_stage(name: &str, deps: Vec<Dep>, outs: Vec<Out>) -> (StageName, Stage) {
    let n = StageName::parse(name).unwrap();
    let s = Stage {
        name: n.clone(),
        cmd: Cmd::Shell("true".into()),
        deps,
        outs,
        env: EnvSpec::Inherit,
        retry: None,
        timeout: None,
        wdir: None,
        persist: false,
        nondeterministic: false,
        hermetic: false,
        params: Vec::new(),
        metrics: Vec::new(),
        plots: Vec::new(),
        side_effects: false,
        on_cache_hit: None,
        resources: Resources::default(),
        frozen: false,
        desc: None,
        meta: None,
        condition: None,
    };
    (n, s)
}

fn linear_abc() -> Workflow {
    let mut map = BTreeMap::new();
    for (n, s) in [
        mk_stage(
            "a",
            Vec::new(),
            vec![Out::new(PathBuf::from("a.out"), OutKind::File)],
        ),
        mk_stage(
            "b",
            vec![Dep::Path(PathBuf::from("a.out"))],
            vec![Out::new(PathBuf::from("b.out"), OutKind::File)],
        ),
        mk_stage(
            "c",
            vec![Dep::Path(PathBuf::from("b.out"))],
            vec![Out::new(PathBuf::from("c.out"), OutKind::File)],
        ),
    ] {
        map.insert(n, s);
    }
    Workflow {
        params: Vec::new(),
        metrics: Vec::new(),
        plots: Vec::new(),
        plot_configs: Vec::new(),
        artifacts: crate::ArtifactMetadata::default(),
        defaults: Defaults::default(),
        stages: map,
        workflow_membership: BTreeMap::new(),
    }
}

fn open_journal_tmp() -> (TempDir, Journal) {
    let tmp = TempDir::new().unwrap();
    let j = Journal::open(&tmp.path().join("journal.db")).unwrap();
    (tmp, j)
}

/// Drive a stage row through the legal transition chain to
/// `target`, so a test can seed "stage X is at state Y".
fn drive_to(j: &Journal, run: Uuid, stage: &str, target: StageState) {
    let chain = [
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
    j.insert_stage_start(run, stage).unwrap();
    for step in chain {
        j.transition(run, stage, 1, step, "{}").unwrap();
        if step == target {
            return;
        }
    }
}

#[test]
fn walk_dag_all_uncommitted_yields_execute() {
    let wf = linear_abc();
    let graph = Graph::build(&wf.stages).unwrap();
    let (_tmp, j) = open_journal_tmp();
    let run = Uuid::now_v7();
    j.insert_run_start(run, "test", "host").unwrap();

    let no_fs = |_: &StageName| FsState::default();
    let report = walk_dag(&graph, &j, run, CliFlags::default(), &no_fs).unwrap();

    for name in ["a", "b", "c"] {
        let s = StageName::parse(name).unwrap();
        assert_eq!(report.action_for(&s), Some(StageAction::Execute));
    }
    // Order is the graph's toposort.
    assert_eq!(
        report.order.iter().map(|n| n.as_str()).collect::<Vec<_>>(),
        vec!["a", "b", "c"]
    );
}

#[test]
fn walk_dag_all_committed_yields_skip() {
    let wf = linear_abc();
    let graph = Graph::build(&wf.stages).unwrap();
    let (_tmp, j) = open_journal_tmp();
    let run = Uuid::now_v7();
    j.insert_run_start(run, "test", "host").unwrap();
    for name in ["a", "b", "c"] {
        drive_to(&j, run, name, StageState::Committed);
    }

    let no_fs = |_: &StageName| FsState::default();
    let report = walk_dag(&graph, &j, run, CliFlags::default(), &no_fs).unwrap();

    for name in ["a", "b", "c"] {
        let s = StageName::parse(name).unwrap();
        assert_eq!(
            report.action_for(&s),
            Some(StageAction::Skip { cached: true })
        );
    }
}

#[test]
fn walk_dag_cascades_restart_from_mid_stage_crash() {
    // Seeds the SIGKILL-mid-stage-2 scenario: A committed, B
    // at Running with a dead pid (no on-disk outs), C never
    // ran. Expected: A skip, B restart-from-resolved, C
    // execute. The cascade rule forces C even though C has no
    // journal row.
    let wf = linear_abc();
    let graph = Graph::build(&wf.stages).unwrap();
    let (_tmp, j) = open_journal_tmp();
    let run = Uuid::now_v7();
    j.insert_run_start(run, "test", "host").unwrap();
    drive_to(&j, run, "a", StageState::Committed);
    drive_to(&j, run, "b", StageState::Running);
    // C: no row at all.

    let fs_getter = |stage: &StageName| match stage.as_str() {
        // B's pid is dead and no on-disk outs survived the kill.
        "b" => FsState {
            child_pid_alive: false,
            outs_match_journal: false,
            staged_xorbs_present: false,
        },
        _ => FsState::default(),
    };
    let report = walk_dag(&graph, &j, run, CliFlags::default(), &fs_getter).unwrap();

    let a = StageName::parse("a").unwrap();
    let b = StageName::parse("b").unwrap();
    let c = StageName::parse("c").unwrap();
    assert_eq!(
        report.action_for(&a),
        Some(StageAction::Skip { cached: true })
    );
    assert_eq!(
        report.action_for(&b),
        Some(StageAction::Resume(ResumeAction::RestartFromResolved))
    );
    assert_eq!(report.action_for(&c), Some(StageAction::Execute));
}

#[test]
fn walk_dag_resumes_from_staged_without_cascading_to_consumer() {
    // When B sits at Hashed with matching on-disk outs, the
    // single-stage decider picks ResumeFromStaged. That is a
    // "mid-publication" resume, not a recompute — C hasn't
    // observed B's outs yet, but they're fixed, so cascading
    // to C is wrong. The cascade rule excludes non-Restart
    // resumes on purpose.
    let wf = linear_abc();
    let graph = Graph::build(&wf.stages).unwrap();
    let (_tmp, j) = open_journal_tmp();
    let run = Uuid::now_v7();
    j.insert_run_start(run, "test", "host").unwrap();
    drive_to(&j, run, "a", StageState::Committed);
    drive_to(&j, run, "b", StageState::Hashed);

    let fs_getter = |stage: &StageName| match stage.as_str() {
        "b" => FsState {
            outs_match_journal: true,
            ..FsState::default()
        },
        _ => FsState::default(),
    };
    let report = walk_dag(&graph, &j, run, CliFlags::default(), &fs_getter).unwrap();

    let a = StageName::parse("a").unwrap();
    let b = StageName::parse("b").unwrap();
    let c = StageName::parse("c").unwrap();
    assert_eq!(
        report.action_for(&a),
        Some(StageAction::Skip { cached: true })
    );
    assert_eq!(
        report.action_for(&b),
        Some(StageAction::Resume(ResumeAction::ResumeFromStaged))
    );
    assert_eq!(report.action_for(&c), Some(StageAction::Execute));
}

#[test]
fn walk_dag_terminal_failed_retries_and_cascades() {
    let wf = linear_abc();
    let graph = Graph::build(&wf.stages).unwrap();
    let (_tmp, j) = open_journal_tmp();
    let run = Uuid::now_v7();
    j.insert_run_start(run, "test", "host").unwrap();
    drive_to(&j, run, "a", StageState::Committed);
    // B reached Staged then transitioned to Failed.
    drive_to(&j, run, "b", StageState::Staged);
    j.transition(run, "b", 1, StageState::Failed, "{}").unwrap();

    let report = walk_dag(&graph, &j, run, CliFlags::default(), &|_: &StageName| {
        FsState::default()
    })
    .unwrap();

    let b = StageName::parse("b").unwrap();
    let c = StageName::parse("c").unwrap();
    assert_eq!(report.action_for(&b), Some(StageAction::Execute));
    assert_eq!(report.action_for(&c), Some(StageAction::Execute));
}

#[test]
fn walk_dag_force_reruns_committed_and_cascades() {
    let wf = linear_abc();
    let graph = Graph::build(&wf.stages).unwrap();
    let (_tmp, j) = open_journal_tmp();
    let run = Uuid::now_v7();
    j.insert_run_start(run, "test", "host").unwrap();
    for name in ["a", "b", "c"] {
        drive_to(&j, run, name, StageState::Committed);
    }
    let cli = CliFlags {
        force: true,
        ..CliFlags::default()
    };
    let report = walk_dag(&graph, &j, run, cli, &|_: &StageName| FsState::default()).unwrap();
    for name in ["a", "b", "c"] {
        let s = StageName::parse(name).unwrap();
        assert_eq!(report.action_for(&s), Some(StageAction::Execute));
    }
}

#[test]
fn walk_dag_diamond_cascades_from_one_branch() {
    // a → b, a → c, b → d, c → d.
    // a committed, b Running (dead pid), c committed.
    // Expected: a skip, b restart, c skip, d execute (because
    // its producer b is about to re-execute).
    let mut map = BTreeMap::new();
    for (n, s) in [
        mk_stage(
            "a",
            Vec::new(),
            vec![Out::new(PathBuf::from("a.out"), OutKind::File)],
        ),
        mk_stage(
            "b",
            vec![Dep::Path(PathBuf::from("a.out"))],
            vec![Out::new(PathBuf::from("b.out"), OutKind::File)],
        ),
        mk_stage(
            "c",
            vec![Dep::Path(PathBuf::from("a.out"))],
            vec![Out::new(PathBuf::from("c.out"), OutKind::File)],
        ),
        mk_stage(
            "d",
            vec![
                Dep::Path(PathBuf::from("b.out")),
                Dep::Path(PathBuf::from("c.out")),
            ],
            vec![Out::new(PathBuf::from("d.out"), OutKind::File)],
        ),
    ] {
        map.insert(n, s);
    }
    let wf = Workflow {
        params: Vec::new(),
        metrics: Vec::new(),
        plots: Vec::new(),
        plot_configs: Vec::new(),
        artifacts: crate::ArtifactMetadata::default(),
        defaults: Defaults::default(),
        stages: map,
        workflow_membership: BTreeMap::new(),
    };
    let graph = Graph::build(&wf.stages).unwrap();
    let (_tmp, journal) = open_journal_tmp();
    let run = Uuid::now_v7();
    journal.insert_run_start(run, "test", "host").unwrap();
    drive_to(&journal, run, "a", StageState::Committed);
    drive_to(&journal, run, "b", StageState::Running);
    drive_to(&journal, run, "c", StageState::Committed);
    drive_to(&journal, run, "d", StageState::Committed);

    let fs_getter = |stage: &StageName| match stage.as_str() {
        "b" => FsState {
            child_pid_alive: false,
            outs_match_journal: false,
            staged_xorbs_present: false,
        },
        _ => FsState::default(),
    };
    let report = walk_dag(&graph, &journal, run, CliFlags::default(), &fs_getter).unwrap();

    let producer_a = StageName::parse("a").unwrap();
    let crashed_b = StageName::parse("b").unwrap();
    let sibling_c = StageName::parse("c").unwrap();
    let sink_d = StageName::parse("d").unwrap();
    assert_eq!(
        report.action_for(&producer_a),
        Some(StageAction::Skip { cached: true })
    );
    assert_eq!(
        report.action_for(&crashed_b),
        Some(StageAction::Resume(ResumeAction::RestartFromResolved))
    );
    // C was untouched and its producer (A) is skipping — no cascade here.
    assert_eq!(
        report.action_for(&sibling_c),
        Some(StageAction::Skip { cached: true })
    );
    // D depends on B, which is about to recompute.
    assert_eq!(report.action_for(&sink_d), Some(StageAction::Execute));
}
