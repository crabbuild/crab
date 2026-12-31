use super::*;
use tempfile::TempDir;

fn open_temp_db() -> (TempDir, AccessDb) {
    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("access.db");
    let db = AccessDb::open(&db_path).unwrap();
    (tmp, db)
}

#[test]
fn schema_creation_is_idempotent() {
    let (_tmp, db) = open_temp_db();
    // Running migrate again should succeed without error.
    db.migrate().unwrap();
}

#[test]
fn record_and_query_access_events() {
    let (_tmp, db) = open_temp_db();

    db.record_access("src/main.rs", 1000, "run-1").unwrap();
    db.record_access("src/lib.rs", 2000, "run-1").unwrap();
    db.record_access("README.md", 3000, "run-1").unwrap();

    // Window of 1500ms from the latest (3000) captures events at 2000 and 3000.
    let events = db.get_recent_events(1500).unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].path, "src/lib.rs");
    assert_eq!(events[1].path, "README.md");

    // Window of 5000ms captures all three.
    let all = db.get_recent_events(5000).unwrap();
    assert_eq!(all.len(), 3);
}

#[test]
fn upsert_co_access_increments_count() {
    let (_tmp, db) = open_temp_db();

    db.upsert_co_access("a.rs", "b.rs", 1000).unwrap();
    db.upsert_co_access("a.rs", "b.rs", 2000).unwrap();
    db.upsert_co_access("a.rs", "b.rs", 3000).unwrap();

    let top = db.top_k("a.rs", 10, 1).unwrap();
    assert_eq!(top, vec!["b.rs"]);

    // Verify count is 3 by querying with min_count=3.
    let top_min3 = db.top_k("a.rs", 10, 3).unwrap();
    assert_eq!(top_min3, vec!["b.rs"]);

    // min_count=4 should return nothing.
    let top_min4 = db.top_k("a.rs", 10, 4).unwrap();
    assert!(top_min4.is_empty());
}

#[test]
fn top_k_returns_ordered_by_count() {
    let (_tmp, db) = open_temp_db();

    // b.rs: count 5
    for i in 0..5 {
        db.upsert_co_access("a.rs", "b.rs", 1000 + i).unwrap();
    }
    // c.rs: count 3
    for i in 0..3 {
        db.upsert_co_access("a.rs", "c.rs", 1000 + i).unwrap();
    }
    // d.rs: count 1
    db.upsert_co_access("a.rs", "d.rs", 1000).unwrap();

    let top2 = db.top_k("a.rs", 2, 1).unwrap();
    assert_eq!(top2, vec!["b.rs", "c.rs"]);

    // k=1 returns only the highest.
    let top1 = db.top_k("a.rs", 1, 1).unwrap();
    assert_eq!(top1, vec!["b.rs"]);
}

#[test]
fn top_k_filters_by_min_count() {
    let (_tmp, db) = open_temp_db();

    db.upsert_co_access("a.rs", "b.rs", 1000).unwrap();
    db.upsert_co_access("a.rs", "b.rs", 2000).unwrap();
    db.upsert_co_access("a.rs", "c.rs", 1000).unwrap();

    // min_count=2 should only return b.rs (count=2).
    let top = db.top_k("a.rs", 10, 2).unwrap();
    assert_eq!(top, vec!["b.rs"]);
}

#[test]
fn decay_removes_old_entries() {
    let (_tmp, db) = open_temp_db();

    // Old events at ts=1000.
    db.record_access("old.rs", 1000, "run-1").unwrap();
    db.upsert_co_access("old.rs", "also_old.rs", 1000).unwrap();

    // Recent events at ts=100_000.
    db.record_access("new.rs", 100_000, "run-2").unwrap();
    db.upsert_co_access("new.rs", "also_new.rs", 100_000)
        .unwrap();

    // Decay with max_age_ms=50_000 — cutoff is 100_000 - 50_000 = 50_000.
    // Events at ts=1000 are older than cutoff.
    let deleted = db.decay(50_000).unwrap();
    assert!(deleted > 0);

    // Old events should be gone.
    let events = db.get_recent_events(200_000).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].path, "new.rs");

    // Old co-access should be gone.
    let top = db.top_k("old.rs", 10, 1).unwrap();
    assert!(top.is_empty());

    // New co-access should remain.
    let top_new = db.top_k("new.rs", 10, 1).unwrap();
    assert_eq!(top_new, vec!["also_new.rs"]);
}

#[test]
fn clear_wipes_both_tables() {
    let (_tmp, db) = open_temp_db();

    db.record_access("a.rs", 1000, "run-1").unwrap();
    db.upsert_co_access("a.rs", "b.rs", 1000).unwrap();

    db.clear().unwrap();

    let events = db.get_recent_events(100_000).unwrap();
    assert!(events.is_empty());

    let top = db.top_k("a.rs", 10, 1).unwrap();
    assert!(top.is_empty());
}

#[test]
fn empty_db_queries_return_empty() {
    let (_tmp, db) = open_temp_db();

    let events = db.get_recent_events(100_000).unwrap();
    assert!(events.is_empty());

    let top = db.top_k("a.rs", 10, 1).unwrap();
    assert!(top.is_empty());
}

#[test]
fn decay_on_empty_db_returns_zero() {
    let (_tmp, db) = open_temp_db();
    let deleted = db.decay(50_000).unwrap();
    assert_eq!(deleted, 0);
}

// --- Async tests ---

#[tokio::test]
async fn async_record_and_query() {
    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("access.db");
    let db = AsyncAccessDb::open(db_path).await.unwrap();

    db.record_access("src/main.rs".into(), 1000, "run-1".into())
        .await
        .unwrap();
    db.record_access("src/lib.rs".into(), 2000, "run-1".into())
        .await
        .unwrap();

    let events = db.get_recent_events(5000).await.unwrap();
    assert_eq!(events.len(), 2);
}

#[tokio::test]
async fn async_upsert_and_top_k() {
    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("access.db");
    let db = AsyncAccessDb::open(db_path).await.unwrap();

    for i in 0..5 {
        db.upsert_co_access("a.rs".into(), "b.rs".into(), 1000 + i)
            .await
            .unwrap();
    }

    let top = db.top_k("a.rs".into(), 10, 3).await.unwrap();
    assert_eq!(top, vec!["b.rs"]);
}

#[tokio::test]
async fn async_decay_and_clear() {
    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("access.db");
    let db = AsyncAccessDb::open(db_path).await.unwrap();

    db.record_access("old.rs".into(), 1000, "run-1".into())
        .await
        .unwrap();
    db.record_access("new.rs".into(), 100_000, "run-2".into())
        .await
        .unwrap();

    let deleted = db.decay(50_000).await.unwrap();
    assert!(deleted > 0);

    db.clear().await.unwrap();
    let events = db.get_recent_events(200_000).await.unwrap();
    assert!(events.is_empty());
}

#[tokio::test]
async fn fire_and_forget_does_not_panic() {
    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("access.db");
    let db = AsyncAccessDb::open(db_path).await.unwrap();

    db.record_access_fire_and_forget("test.rs".into(), 1000, "run-1".into());

    // Give the spawned task time to complete.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    let events = db.get_recent_events(5000).await.unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].path, "test.rs");
}
