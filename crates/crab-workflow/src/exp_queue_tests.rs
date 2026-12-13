use super::*;

fn make_entry(id: &str) -> ExpQueueEntry {
    ExpQueueEntry {
        id: id.to_owned(),
        queued_at: "2026-05-05T12:00:00Z".to_owned(),
        base_commit: "abc123".to_owned(),
        name: None,
        message: None,
        param_overrides: BTreeMap::from([("train.lr".to_owned(), "0.01".to_owned())]),
        targets: Vec::new(),
        recursive: false,
        single_item: false,
        downstream: false,
        force_downstream: false,
        pipeline: false,
        all_pipelines: false,
        glob: false,
        copy_paths: Vec::new(),
        status: ExpStatus::Pending,
    }
}

#[test]
fn enqueue_and_list_all() {
    let tmp = tempfile::tempdir().unwrap();
    let queue = ExpQueue::new(tmp.path().join("exp-queue"));

    queue.enqueue(&make_entry("exp-001")).unwrap();
    queue.enqueue(&make_entry("exp-002")).unwrap();

    let all = queue.list_all().unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].id, "exp-001");
    assert_eq!(all[1].id, "exp-002");
}

#[test]
fn list_pending_filters_by_status() {
    let tmp = tempfile::tempdir().unwrap();
    let queue = ExpQueue::new(tmp.path().join("exp-queue"));

    let mut running = make_entry("exp-001");
    running.status = ExpStatus::Running;
    queue.enqueue(&running).unwrap();
    queue.enqueue(&make_entry("exp-002")).unwrap();

    let pending = queue.list_pending().unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].id, "exp-002");
}

#[test]
fn update_status_persists() {
    let tmp = tempfile::tempdir().unwrap();
    let queue = ExpQueue::new(tmp.path().join("exp-queue"));

    queue.enqueue(&make_entry("exp-001")).unwrap();
    queue.update_status("exp-001", ExpStatus::Running).unwrap();

    let all = queue.list_all().unwrap();
    assert_eq!(all[0].status, ExpStatus::Running);
}

#[test]
fn update_status_not_found() {
    let tmp = tempfile::tempdir().unwrap();
    let queue = ExpQueue::new(tmp.path().join("exp-queue"));
    std::fs::create_dir_all(tmp.path().join("exp-queue")).unwrap();

    let result = queue.update_status("nonexistent", ExpStatus::Done);
    assert!(result.is_err());
}

#[test]
fn remove_deletes_entry() {
    let tmp = tempfile::tempdir().unwrap();
    let queue = ExpQueue::new(tmp.path().join("exp-queue"));

    queue.enqueue(&make_entry("exp-001")).unwrap();
    queue.remove("exp-001").unwrap();

    let all = queue.list_all().unwrap();
    assert!(all.is_empty());
}

#[test]
fn remove_idempotent_for_missing() {
    let tmp = tempfile::tempdir().unwrap();
    let queue = ExpQueue::new(tmp.path().join("exp-queue"));
    std::fs::create_dir_all(tmp.path().join("exp-queue")).unwrap();

    // Removing a non-existent entry should succeed silently.
    queue.remove("nonexistent").unwrap();
}

#[test]
fn list_all_returns_empty_when_dir_missing() {
    let tmp = tempfile::tempdir().unwrap();
    let queue = ExpQueue::new(tmp.path().join("does-not-exist"));

    let all = queue.list_all().unwrap();
    assert!(all.is_empty());
}

#[test]
fn generate_id_is_uuidv7_experiment_id() {
    let id = ExpQueue::generate_id();
    let parsed: ExperimentId = id.parse().unwrap();
    assert_eq!(parsed.to_string(), id);
}

#[test]
fn generate_id_is_unique() {
    let ids: Vec<String> = (0..100).map(|_| ExpQueue::generate_id()).collect();
    let unique: std::collections::HashSet<&String> = ids.iter().collect();
    assert_eq!(unique.len(), ids.len(), "generated duplicate IDs");
}

#[test]
fn serde_round_trip() {
    let entry = make_entry("exp-test-001");
    let json = serde_json::to_string_pretty(&entry).unwrap();
    let parsed: ExpQueueEntry = serde_json::from_str(&json).unwrap();
    assert_eq!(entry, parsed);
}

#[test]
fn serde_accepts_entry_without_target_fields() {
    let json = r#"{
  "id": "exp-test-001",
  "queued_at": "2026-05-05T12:00:00Z",
  "base_commit": "abc123",
  "name": null,
  "param_overrides": {
    "train.lr": "0.01"
  },
  "status": "pending"
}"#;

    let parsed: ExpQueueEntry = serde_json::from_str(json).unwrap();
    assert!(parsed.message.is_none());
    assert!(parsed.targets.is_empty());
    assert!(!parsed.recursive);
    assert!(!parsed.single_item);
    assert!(!parsed.downstream);
    assert!(!parsed.force_downstream);
    assert!(!parsed.pipeline);
    assert!(!parsed.all_pipelines);
    assert!(!parsed.glob);
    assert!(parsed.copy_paths.is_empty());
}

#[test]
fn status_serializes_lowercase() {
    let json = serde_json::to_string(&ExpStatus::Pending).unwrap();
    assert_eq!(json, "\"pending\"");

    let json = serde_json::to_string(&ExpStatus::Running).unwrap();
    assert_eq!(json, "\"running\"");

    let json = serde_json::to_string(&ExpStatus::Done).unwrap();
    assert_eq!(json, "\"done\"");

    let json = serde_json::to_string(&ExpStatus::Failed).unwrap();
    assert_eq!(json, "\"failed\"");
}
