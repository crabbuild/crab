use super::*;
use tempfile::TempDir;

fn sample_merge_record() -> OpRecord {
    OpRecord {
        id: Uuid::new_v4(),
        op: Op::Merge {
            from: "feature/login".to_owned(),
            into: "main".to_owned(),
            strategy: MergeStrategy::MergeCommit,
            message: Some("Merge feature/login into main".to_owned()),
        },
        state: OpState::InProgress,
        created_at: Utc::now(),
        paused_reason: None,
    }
}

fn sample_rebase_record() -> OpRecord {
    OpRecord {
        id: Uuid::new_v4(),
        op: Op::Rebase {
            onto: "main".to_owned(),
            branch: "feature/signup".to_owned(),
            todo: Some(vec![TodoItem {
                sha: "abc1234".to_owned(),
                action: TodoAction::Pick,
                subject: "add signup form".to_owned(),
            }]),
        },
        state: OpState::InProgress,
        created_at: Utc::now(),
        paused_reason: None,
    }
}

fn sample_cherry_pick_record() -> OpRecord {
    OpRecord {
        id: Uuid::new_v4(),
        op: Op::CherryPick {
            shas: vec!["deadbeef".to_owned(), "cafebabe".to_owned()],
            target: "release/1.0".to_owned(),
        },
        state: OpState::InProgress,
        created_at: Utc::now(),
        paused_reason: None,
    }
}

#[test]
fn save_and_load_round_trip() {
    let tmp = TempDir::new().unwrap();
    let ops_dir = tmp.path().join("ops");

    let original = sample_merge_record();
    original.save(&ops_dir).unwrap();

    let path = ops_dir.join(format!("{}.json", original.id));
    let loaded = OpRecord::load(&path).unwrap();

    assert_eq!(original.id, loaded.id);
    assert_eq!(original.op, loaded.op);
    assert_eq!(original.state, loaded.state);
    assert_eq!(original.paused_reason, loaded.paused_reason);
}

#[test]
fn load_all_finds_multiple_records() {
    let tmp = TempDir::new().unwrap();
    let ops_dir = tmp.path().join("ops");

    let r1 = sample_merge_record();
    let r2 = sample_rebase_record();
    let r3 = sample_cherry_pick_record();

    r1.save(&ops_dir).unwrap();
    r2.save(&ops_dir).unwrap();
    r3.save(&ops_dir).unwrap();

    let all = load_all(&ops_dir).unwrap();
    assert_eq!(all.len(), 3);

    let ids: Vec<Uuid> = all.iter().map(|r| r.id).collect();
    assert!(ids.contains(&r1.id));
    assert!(ids.contains(&r2.id));
    assert!(ids.contains(&r3.id));
}

#[test]
fn transition_in_progress_to_paused() {
    let mut record = sample_merge_record();
    assert_eq!(record.state, OpState::InProgress);

    record
        .transition(OpState::Paused, Some("conflicts in 3 files".to_owned()))
        .unwrap();

    assert_eq!(record.state, OpState::Paused);
    assert_eq!(
        record.paused_reason.as_deref(),
        Some("conflicts in 3 files")
    );
}

#[test]
fn transition_done_to_anything_fails() {
    let mut record = sample_merge_record();
    record.state = OpState::Done;

    let err = record.transition(OpState::InProgress, None).unwrap_err();
    assert!(err.to_string().contains("illegal op state transition"));

    let err = record.transition(OpState::Paused, None).unwrap_err();
    assert!(err.to_string().contains("illegal op state transition"));

    let err = record.transition(OpState::Aborted, None).unwrap_err();
    assert!(err.to_string().contains("illegal op state transition"));
}

#[test]
fn transition_paused_to_in_progress() {
    let mut record = sample_merge_record();
    record
        .transition(OpState::Paused, Some("conflicts".to_owned()))
        .unwrap();

    record.transition(OpState::InProgress, None).unwrap();

    assert_eq!(record.state, OpState::InProgress);
    assert_eq!(record.paused_reason, None);
}

#[test]
fn delete_removes_file() {
    let tmp = TempDir::new().unwrap();
    let ops_dir = tmp.path().join("ops");

    let record = sample_merge_record();
    record.save(&ops_dir).unwrap();

    let path = ops_dir.join(format!("{}.json", record.id));
    assert!(path.exists());

    record.delete(&ops_dir).unwrap();
    assert!(!path.exists());
}

#[test]
fn load_all_returns_empty_for_missing_dir() {
    let tmp = TempDir::new().unwrap();
    let ops_dir = tmp.path().join("nonexistent");

    let all = load_all(&ops_dir).unwrap();
    assert!(all.is_empty());
}

#[test]
fn transition_aborted_is_terminal() {
    let mut record = sample_merge_record();
    record.state = OpState::Aborted;

    let err = record.transition(OpState::InProgress, None).unwrap_err();
    assert!(err.to_string().contains("illegal op state transition"));
}

#[test]
fn ops_dir_for_repo_returns_expected_path() {
    let work_dir = Path::new("/home/user/my-repo");
    let expected = PathBuf::from("/home/user/my-repo/.crab/desktop/ops");
    assert_eq!(ops_dir_for_repo(work_dir), expected);
}
