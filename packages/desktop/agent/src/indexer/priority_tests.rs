use super::*;
use std::time::Duration;

#[test]
fn pop_returns_highest_priority_first() {
    let mut q = PriorityQueue::new();
    let now = Instant::now();

    q.push(IndexJob {
        repo_id: "bg-repo".into(),
        kind: IndexKind::GitLog,
        priority: IndexPriority::Background,
        queued_at: now,
    });
    q.push(IndexJob {
        repo_id: "active-repo".into(),
        kind: IndexKind::GitLog,
        priority: IndexPriority::Active,
        queued_at: now,
    });
    q.push(IndexJob {
        repo_id: "recent-repo".into(),
        kind: IndexKind::FileSummary,
        priority: IndexPriority::Recent,
        queued_at: now,
    });

    let first = q.pop().expect("should have a job");
    assert_eq!(first.repo_id, "active-repo");

    let second = q.pop().expect("should have a job");
    assert_eq!(second.repo_id, "recent-repo");

    let third = q.pop().expect("should have a job");
    assert_eq!(third.repo_id, "bg-repo");
}

#[test]
fn older_jobs_come_first_at_same_priority() {
    let mut q = PriorityQueue::new();
    let earlier = Instant::now();
    let later = earlier + Duration::from_secs(1);

    q.push(IndexJob {
        repo_id: "newer".into(),
        kind: IndexKind::FileSummary,
        priority: IndexPriority::Recent,
        queued_at: later,
    });
    q.push(IndexJob {
        repo_id: "older".into(),
        kind: IndexKind::GitLog,
        priority: IndexPriority::Recent,
        queued_at: earlier,
    });

    let first = q.pop().expect("should have a job");
    assert_eq!(first.repo_id, "older");
}

#[test]
fn push_deduplicates_by_repo_id_and_kind() {
    let mut q = PriorityQueue::new();
    let now = Instant::now();

    q.push(IndexJob {
        repo_id: "repo-a".into(),
        kind: IndexKind::FileSummary,
        priority: IndexPriority::Background,
        queued_at: now,
    });
    q.push(IndexJob {
        repo_id: "repo-a".into(),
        kind: IndexKind::FileSummary,
        priority: IndexPriority::Active,
        queued_at: now,
    });

    assert_eq!(q.len(), 1);
    let job = q.pop().expect("should have a job");
    assert_eq!(job.priority, IndexPriority::Active);
}

#[test]
fn push_keeps_higher_priority_on_duplicate() {
    let mut q = PriorityQueue::new();
    let now = Instant::now();

    // Push with Active first, then Background — should keep Active.
    q.push(IndexJob {
        repo_id: "repo-a".into(),
        kind: IndexKind::GitLog,
        priority: IndexPriority::Active,
        queued_at: now,
    });
    q.push(IndexJob {
        repo_id: "repo-a".into(),
        kind: IndexKind::GitLog,
        priority: IndexPriority::Background,
        queued_at: now,
    });

    assert_eq!(q.len(), 1);
    let job = q.pop().expect("should have a job");
    assert_eq!(job.priority, IndexPriority::Active);
}

#[test]
fn promote_upgrades_matching_jobs() {
    let mut q = PriorityQueue::new();
    let now = Instant::now();

    q.push(IndexJob {
        repo_id: "repo-a".into(),
        kind: IndexKind::FileSummary,
        priority: IndexPriority::Background,
        queued_at: now,
    });
    q.push(IndexJob {
        repo_id: "repo-a".into(),
        kind: IndexKind::GitLog,
        priority: IndexPriority::Background,
        queued_at: now,
    });
    q.push(IndexJob {
        repo_id: "repo-b".into(),
        kind: IndexKind::FileSummary,
        priority: IndexPriority::Background,
        queued_at: now,
    });

    q.promote("repo-a", IndexPriority::Active);

    // repo-a jobs should come out first.
    let first = q.pop().expect("should have a job");
    assert_eq!(first.repo_id, "repo-a");
    let second = q.pop().expect("should have a job");
    assert_eq!(second.repo_id, "repo-a");
    let third = q.pop().expect("should have a job");
    assert_eq!(third.repo_id, "repo-b");
    assert_eq!(third.priority, IndexPriority::Background);
}

#[test]
fn promote_does_not_downgrade() {
    let mut q = PriorityQueue::new();
    let now = Instant::now();

    q.push(IndexJob {
        repo_id: "repo-a".into(),
        kind: IndexKind::FileSummary,
        priority: IndexPriority::Active,
        queued_at: now,
    });

    q.promote("repo-a", IndexPriority::Recent);

    let job = q.pop().expect("should have a job");
    assert_eq!(job.priority, IndexPriority::Active);
}

#[test]
fn is_empty_and_len() {
    let mut q = PriorityQueue::new();
    assert!(q.is_empty());
    assert_eq!(q.len(), 0);

    q.push(IndexJob {
        repo_id: "r".into(),
        kind: IndexKind::PointerMeta,
        priority: IndexPriority::Recent,
        queued_at: Instant::now(),
    });

    assert!(!q.is_empty());
    assert_eq!(q.len(), 1);

    q.pop();
    assert!(q.is_empty());
}
